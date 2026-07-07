//! `octans-nodes` — the standard node library.
//!
//! This is the first real consumer of the `#[node]` macro and proves it works *across a crate
//! boundary* (the actual plugin-author scenario). Each node is a plain struct (its fields are
//! construction-time config) plus an `impl` block with a typed `process` — the macro derives
//! the `Node` impl, the port specs, and the type-erase glue.

use octans_core::{
    Catalog, Context, Gather, Inputs, Node, NodeRegistry, Outputs, PortSpec, RegisteredType,
    Registry, Scatter, Shape, TypeDescriptor, TypeId, TypeSpec, Value,
};
use octans_macros::{node, NodeParams};
use serde::{Deserialize, Serialize};

pub mod diag;
pub use diag::*;
pub mod imageops;
pub use imageops::*;
pub mod mathx;
pub use mathx::*;
pub mod recfile;
pub use recfile::*;
pub mod tracking;
pub use tracking::*;
pub mod vecx;
pub use vecx::*;

/// A source that emits a fixed `Vector<T>` for any registered element type (handy for feeding
/// `Map`/`Triangulate`/etc. from constant data).
pub struct VecConst<T> {
    pub items: Vec<T>,
}

impl<T: RegisteredType + Clone + Serialize + serde::de::DeserializeOwned> Node for VecConst<T> {
    fn node_type(&self) -> &'static str {
        "octans.std.vec_const"
    }
    fn to_json(&self) -> serde_json::Value {
        // `{ elem, items }` — the element type id + the serialized constant items, so it
        // round-trips through save/load (rebuilt via `vec_const_dyn`).
        serde_json::json!({ "elem": T::ID, "items": self.items })
    }
    fn inputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new(
            "items",
            TypeSpec {
                id: T::ID,
                shape: Shape::Vector(None),
            },
        )]
    }
    fn process(&self, _c: &Context, _l: &mut dyn std::any::Any, _i: &Inputs, out: &mut Outputs) {
        out.set_value(
            "items",
            Value::vector(self.items.iter().cloned().map(Value::new).collect()),
        );
    }
}

/// Rebuild a `VecConst<T>` from its `{ elem, items }` config, dispatching the runtime element id
/// to the compile-time type (the runtime-string → type gap, like `log_dyn`). Covers the primitive
/// scalars plus the tracking types used by scenes; `None` for anything else.
pub fn vec_const_dyn(elem: &str, items: &serde_json::Value) -> Option<Box<dyn Node>> {
    macro_rules! mk {
        ($t:ty) => {{
            let items: Vec<$t> = serde_json::from_value(items.clone()).ok()?;
            Some(Box::new(VecConst { items }) as Box<dyn Node>)
        }};
    }
    match elem {
        "octans.bool" => mk!(bool),
        "octans.i32" => mk!(i32),
        "octans.i64" => mk!(i64),
        "octans.u8" => mk!(u8),
        "octans.u16" => mk!(u16),
        "octans.u32" => mk!(u32),
        "octans.u64" => mk!(u64),
        "octans.f32" => mk!(f32),
        "octans.f64" => mk!(f64),
        "octans.track.pt3" => mk!(crate::Pt3),
        "octans.track.px" => mk!(crate::Px),
        "octans.track.proj" => mk!(crate::Proj),
        _ => None,
    }
}

/// Stable id for the grayscale image type.
pub const T_IMAGE: TypeId = "octans.std.image";

/// A grayscale `u8` image. Shared cheaply via the enclosing `Value`'s `Arc`; a fresh `px`
/// buffer is allocated only when a node *computes* a new image (not for transport).
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u8>,
}

impl RegisteredType for Image {
    const ID: TypeId = T_IMAGE;
}

// Concise Debug (dimensions only) so an `Image` is loggable/probeable without dumping the whole
// pixel buffer.
impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}x{})", self.w, self.h)
    }
}

/// Register the standard node-library types into a [`Registry`].
/// (Primitives like `u32` are registered separately via `octans_core::register_primitives`.)
pub fn register_node_types(reg: &mut Registry) {
    reg.register_type(
        TypeDescriptor::new(T_IMAGE, "Image (grayscale, u8)")
            .with_eq(octans_core::eq_via::<Image>)
            .with_serde(octans_core::ser_via::<Image>, octans_core::de_via::<Image>),
    );
}

/// Register deserialization factories for the serde-able standard nodes, so a `GraphSpec` can be
/// rebuilt into a live graph.
pub fn register_std_factories(reg: &mut NodeRegistry) {
    // VecConst is generic → a dispatch factory on the `elem` id (not register_serde).
    reg.register("octans.std.vec_const", |cfg| {
        let elem = cfg
            .get("elem")
            .and_then(|v| v.as_str())
            .unwrap_or("octans.f64");
        let items = cfg
            .get("items")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]));
        vec_const_dyn(elem, &items)
            .unwrap_or_else(|| Box::new(VecConst::<f64> { items: Vec::new() }))
    });
    reg.register_serde::<SyntheticCamera>("octans.std.synthetic_camera");
    reg.register_serde::<Threshold>("octans.std.threshold");
    reg.register_serde::<BlobCount>("octans.std.blob_count");
    reg.register_serde::<Report>("octans.std.report");
    reg.register_serde::<AutoThreshold>("octans.std.auto_threshold");
    reg.register_serde::<MovingPoint>("octans.track.moving_point");
    reg.register_serde::<CameraSim>("octans.track.camera_sim");
    reg.register_serde::<Centroid>("octans.track.centroid");
    reg.register_serde::<ThresholdCentroid>("octans.track.threshold_centroid");
    register_math_factories(reg);
    register_vector_factories(reg);
    register_image_factories(reg);

    // Structural fan-in/out & routing: config is `{elem, arity}`, built via `new_dyn` (the
    // element id is leaked to 'static — bounded by the number of distinct registered types).
    fn elem_arity(cfg: &serde_json::Value) -> (TypeSpec, usize) {
        let elem: &'static str = Box::leak(
            cfg.get("elem")
                .and_then(|v| v.as_str())
                .unwrap_or("octans.f64")
                .to_string()
                .into_boxed_str(),
        );
        let arity = cfg.get("arity").and_then(|v| v.as_u64()).unwrap_or(2) as usize;
        (TypeSpec::scalar(elem), arity.clamp(1, 64))
    }
    reg.register("octans.core.gather", |cfg| {
        let (elem, n) = elem_arity(cfg);
        Box::new(octans_core::Gather::new_dyn(elem, n))
    });
    reg.register("octans.core.scatter", |cfg| {
        let (elem, n) = elem_arity(cfg);
        Box::new(octans_core::Scatter::new_dyn(elem, n))
    });
    reg.register("octans.core.switch", |cfg| {
        let (elem, n) = elem_arity(cfg);
        Box::new(octans_core::Switch::new_dyn(elem, n))
    });
    // Zero-config nodes.
    reg.register("octans.track.triangulate", |_| Box::new(Triangulate));
    reg.register("octans.core.loop_index", |_| {
        Box::new(octans_core::LoopIndex)
    });
    reg.register("octans.core.tombstone", |_| octans_core::tombstone());
    reg.register("octans.core.reroute", |cfg| {
        let elem: &'static str = Box::leak(
            cfg.get("elem")
                .and_then(|v| v.as_str())
                .unwrap_or("octans.f64")
                .to_string()
                .into_boxed_str(),
        );
        Box::new(Reroute::new_dyn(TypeSpec::scalar(elem)))
    });
    // Group Input / Output: a zone's interface as first-class body nodes (echo passthroughs).
    reg.register(octans_core::GROUP_INPUT_TYPE, |cfg| {
        Box::new(octans_core::group_io::group_io_from_json(true, cfg))
    });
    reg.register(octans_core::GROUP_OUTPUT_TYPE, |cfg| {
        Box::new(octans_core::group_io::group_io_from_json(false, cfg))
    });
    // Diagnostics (generic over primitive element types).
    reg.register("octans.diag.log_fmt", |cfg| {
        Box::new(LogFmt::from_json(cfg))
    });
    reg.register("octans.diag.log", |cfg| {
        let level = diag::level_of(cfg.get("level").and_then(|v| v.as_str()).unwrap_or("info"));
        let source = cfg.get("source").and_then(|v| v.as_str()).unwrap_or("log");
        let elem = cfg
            .get("elem")
            .and_then(|v| v.as_str())
            .unwrap_or("octans.f64");
        log_dyn(elem, level, source)
            .unwrap_or_else(|| log_dyn("octans.f64", level, source).unwrap())
    });
    reg.register("octans.diag.probe", |cfg| {
        let level = diag::level_of(cfg.get("level").and_then(|v| v.as_str()).unwrap_or("info"));
        let label = cfg.get("label").and_then(|v| v.as_str()).unwrap_or("probe");
        let elem = cfg
            .get("elem")
            .and_then(|v| v.as_str())
            .unwrap_or("octans.f64");
        probe_dyn(elem, label, level)
            .unwrap_or_else(|| probe_dyn("octans.f64", label, level).unwrap())
    });
}

/// Register the standard node types into a [`Catalog`] (for a GUI palette). Each entry is derived
/// from a sample instance — see [`Catalog::add`]. Generic/structural nodes are sampled at a
/// representative type/arity.
pub fn register_std_catalog(cat: &mut Catalog) {
    // sources / image
    cat.add(|| SyntheticCamera {
        w: 64,
        h: 64,
        blobs: vec![],
    });
    cat.add(|| Threshold);
    cat.add(|| BlobCount);
    cat.add(|| Report {
        label: "report".into(),
    });
    // NOTE: LogFmt is intentionally NOT catalogued yet — the UI can't configure its `{{name}}`
    // template args, so a catalogued default (one `value` arg) can't reproduce the scenes' custom
    // args (thr/count). Add it here once an arg editor exists (see uiprobe add_node/log_fmt gap).
    cat.add(|| VecConst::<f64> { items: Vec::new() });
    cat.add(|| AutoThreshold {
        target: 1,
        gain: 1,
        min: 0,
        max: 255,
    });
    // tracking
    cat.add(|| MovingPoint {
        start: [0.0; 3],
        vel: [0.0; 3],
    });
    cat.add(|| CameraSim {
        center: [0.0; 3],
        w: 64,
        h: 64,
        f: 100.0,
    });
    cat.add(|| Centroid {
        w: 64,
        h: 64,
        f: 100.0,
    });
    cat.add(|| ThresholdCentroid {
        w: 64,
        h: 64,
        f: 100.0,
        thr: 128,
    });
    cat.add(|| Triangulate);
    // diagnostics (generic — sampled at a concrete type)
    cat.add(|| Log::<u32>::info("log"));
    cat.add(|| Probe::<u32>::new("probe"));
    // core structural / generic (representative type & arity)
    cat.add(|| Gather::new::<f64>(2));
    cat.add(|| Scatter::new::<f64>(2));
    cat.add(|| octans_core::LoopIndex);
    cat.add(|| Reroute::new_dyn(octans_core::TypeSpec::scalar("octans.f64")));
    // math / logic / conversions / vectors / image compositor
    register_math_catalog(cat);
    register_vector_catalog(cat);
    register_image_catalog(cat);
}

/// A source: emits a frame with known bright disks on a dim background. A *known* blob count
/// lets the slice assert correctness, not just "it ran".
#[derive(Serialize, Deserialize, NodeParams)]
pub struct SyntheticCamera {
    /// Frame width in pixels.
    #[param(min = 1, max = 4096)]
    pub w: usize,
    /// Frame height in pixels.
    #[param(min = 1, max = 4096)]
    pub h: usize,
    /// Bright disks to render, as `(cx, cy, r)`.
    pub blobs: Vec<(i32, i32, i32)>,
}

#[node(id = "octans.std.synthetic_camera", out = "frame", serde, params)]
impl SyntheticCamera {
    fn process(&self) -> Image {
        let mut px = vec![30u8; self.w * self.h]; // dim background
        for &(cx, cy, r) in &self.blobs {
            let r2 = r * r;
            for y in (cy - r).max(0)..(cy + r + 1).min(self.h as i32) {
                for x in (cx - r).max(0)..(cx + r + 1).min(self.w as i32) {
                    let (dx, dy) = (x - cx, y - cy);
                    if dx * dx + dy * dy <= r2 {
                        px[y as usize * self.w + x as usize] = 220;
                    }
                }
            }
        }
        Image {
            w: self.w,
            h: self.h,
            px,
        }
    }
}

/// Threshold an image into a binary (`0`/`255`) mask.
///
/// `thr` is a **parameter port** (default `128`): leave it unconnected and it uses the default,
/// or wire an optimizer to it to drive it per camera at runtime.
#[derive(Serialize, Deserialize)]
pub struct Threshold;

#[node(id = "octans.std.threshold", out = "mask", serde)]
impl Threshold {
    fn process(&self, image: &Image, #[param(default = 128u8)] thr: &u8) -> Image {
        let t = *thr;
        let px = image
            .px
            .iter()
            .map(|&p| if p >= t { 255 } else { 0 })
            .collect();
        Image {
            w: image.w,
            h: image.h,
            px,
        }
    }
}

/// Count connected components of value `255` (4-connectivity flood fill).
#[derive(Serialize, Deserialize)]
pub struct BlobCount;

#[node(id = "octans.std.blob_count", out = "count", serde)]
impl BlobCount {
    fn process(&self, mask: &Image) -> u32 {
        let (w, h) = (mask.w, mask.h);
        let mut seen = vec![false; w * h];
        let mut stack: Vec<usize> = Vec::new();
        let mut count: u32 = 0;

        for start in 0..w * h {
            if mask.px[start] != 255 || seen[start] {
                continue;
            }
            count += 1;
            seen[start] = true;
            stack.push(start);
            while let Some(idx) = stack.pop() {
                let (x, y) = (idx % w, idx / w);
                let mut neigh = [None; 4];
                if x > 0 {
                    neigh[0] = Some(idx - 1);
                }
                if x + 1 < w {
                    neigh[1] = Some(idx + 1);
                }
                if y > 0 {
                    neigh[2] = Some(idx - w);
                }
                if y + 1 < h {
                    neigh[3] = Some(idx + w);
                }
                for ni in neigh.into_iter().flatten() {
                    if mask.px[ni] == 255 && !seen[ni] {
                        seen[ni] = true;
                        stack.push(ni);
                    }
                }
            }
        }
        count
    }
}

/// The optimizer's per-instance controller memory: the current threshold. Starts high so the
/// loop visibly hunts downward into range. One of these per lane when the optimizer is fanned
/// out over cameras.
#[derive(Debug)]
pub struct AutoThresholdState {
    pub thr: u8,
}

impl Default for AutoThresholdState {
    fn default() -> Self {
        Self { thr: 255 }
    }
}

/// A proportional optimizer: nudges a threshold toward whatever value yields `target` blobs.
///
/// Its controller memory lives in **local state** (`AutoThresholdState`) — node-local, runtime-
/// owned, replicated per lane. It observes the downstream blob count through a single portal
/// (last tick) and drives `Threshold.thr` this tick. Wire: `BlobCount.count ─portal→ count`,
/// and `thr → Threshold.thr`.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct AutoThreshold {
    /// Desired blob count the controller drives toward.
    pub target: u32,
    /// Proportional gain (threshold steps per blob of error).
    pub gain: i32,
    /// Lower clamp for the threshold.
    #[param(min = 0, max = 255)]
    pub min: u8,
    /// Upper clamp for the threshold.
    #[param(min = 0, max = 255)]
    pub max: u8,
}

#[node(id = "octans.std.auto_threshold", out = "thr", serde, params)]
impl AutoThreshold {
    fn process(&self, #[local] s: &mut AutoThresholdState, count: &u32) -> u8 {
        let err = *count as i32 - self.target as i32; // >0: too many blobs -> raise threshold
        s.thr = (s.thr as i32 + self.gain * err).clamp(self.min as i32, self.max as i32) as u8;
        s.thr
    }
}

/// A sink: prints the blob count. (Later: a viewer / a boundary output of the embedded graph.)
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub label: String,
}

#[node(id = "octans.std.report", serde)]
impl Report {
    fn process(&self, count: &u32) {
        eprintln!("[{}] blobs detected: {}", self.label, count);
    }
}
