//! Example scenes, built in code (there's no editor yet). Each returns a compiled `(Graph, Mira)`
//! ready to tick — mirroring `octans-nodes/examples/{tracker,diagnostics}.rs`.

use octans_core::{
    Context, Gather, Graph, Inputs, Mira, Node, NodeId, Outputs, PortSpec, RegisteredType,
    Registry, StrategyHandle,
};
use octans_nodes::*;
use std::any::Any;

/// A built scene: the graph + compiled engine, plus editor metadata — strategy handles (Pyxis),
/// data templates, composite→template registrations (branch tabs / fullscreen / zone sync), and
/// group frames.
pub struct Scene {
    pub graph: Graph,
    pub engine: Mira,
    pub strategies: Vec<(NodeId, StrategyHandle)>,
    pub templates: Vec<(String, octans_core::BodySpec)>,
    pub composites: std::collections::HashMap<usize, crate::CompositeInfo>,
    pub frames: Vec<(String, Vec<usize>)>,
}

/// Which built-in scene to show. `Blank` is an empty canvas to build your own scene on (then
/// File → Save it out and Load it back — your own scenes are just saved graphs).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SceneKind {
    Blank,
    Tracker,
    Diagnostics,
    Robustness,
    Strategy,
    Playground,
    Branches,
    Loops,
    Fib,
    Examples,
}

impl SceneKind {
    pub const ALL: [SceneKind; 10] = [
        SceneKind::Blank,
        SceneKind::Tracker,
        SceneKind::Diagnostics,
        SceneKind::Robustness,
        SceneKind::Strategy,
        SceneKind::Playground,
        SceneKind::Branches,
        SceneKind::Loops,
        SceneKind::Fib,
        SceneKind::Examples,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SceneKind::Blank => "✨ blank",
            SceneKind::Tracker => "tracker",
            SceneKind::Diagnostics => "diagnostics",
            SceneKind::Robustness => "robustness",
            SceneKind::Strategy => "strategy",
            SceneKind::Playground => "playground",
            SceneKind::Branches => "branches",
            SceneKind::Loops => "loops",
            SceneKind::Fib => "fib strategies",
            SceneKind::Examples => "loop/sim/map examples",
        }
    }
    pub fn build(self) -> Scene {
        match self {
            SceneKind::Blank => Scene::plain(blank()),
            SceneKind::Tracker => tracker(),
            SceneKind::Diagnostics => Scene::plain(diagnostics()),
            SceneKind::Robustness => Scene::plain(robustness()),
            SceneKind::Strategy => strategy_scene(),
            SceneKind::Playground => Scene::plain(playground()),
            SceneKind::Branches => branches(),
            SceneKind::Loops => loops(),
            SceneKind::Fib => fib_scene(),
            SceneKind::Examples => examples(),
        }
    }
}

impl Scene {
    fn plain((graph, engine): (Graph, Mira)) -> Scene {
        Scene {
            graph,
            engine,
            strategies: Vec::new(),
            templates: Vec::new(),
            composites: std::collections::HashMap::new(),
            frames: Vec::new(),
        }
    }
}

fn std_factories() -> std::sync::Arc<octans_core::NodeRegistry> {
    let mut f = octans_core::NodeRegistry::new();
    crate::register_std_factories_all(&mut f);
    std::sync::Arc::new(f)
}

/// A type registry with EVERY registered type (primitives + std nodes + tracking). Every editable
/// scene graph uses this, because the palette can drop any catalog node — so its output type must
/// already be registered, or wiring it fails with `UnregisteredType` (e.g. an `octans.track.pt3`
/// from CombineXYZ in a scene that only registered primitives).
fn scene_registry() -> Registry {
    let mut reg = Registry::new();
    octans_core::register_primitives(&mut reg);
    register_node_types(&mut reg);
    register_tracking_types(&mut reg);
    reg
}

/// An empty canvas — the starting point for building your own scene (add nodes from the palette,
/// then File → Save). Registers every type so any catalog node wires up.
fn blank() -> (Graph, Mira) {
    let g = Graph::new(scene_registry());
    let engine = Mira::compile(&g).expect("empty graph compiles");
    (g, engine)
}

/// Multi-camera tracker, data-parallel: MovingPoint → N×CameraSim → Gather frames →
/// Map(detect body over the lanes, one per camera) → Triangulate. The `Map` replaces the old
/// hand-unrolled N copies of the detect pipeline — it scales to any camera count and fans the
/// lanes over rayon.
pub fn tracker() -> Scene {
    use octans_core::{BodySpec, GroupTemplate, Map};
    let (w, h, f) = (256usize, 256usize, 400.0f64);
    let centers = [[-1.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0]];

    let reg = scene_registry();
    let mut g = Graph::new(reg);
    let facs = std_factories();

    let pt = g.add(MovingPoint {
        start: [0.0, 0.0, 5.0],
        vel: [0.05, 0.0, 0.0],
    });

    // The per-camera detect pipeline (threshold → centroid) as ONE reusable body...
    let detect_spec: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.std.threshold", "config": null },
            { "type": "octans.track.centroid", "config": { "w": w, "h": h, "f": f } },
        ],
        "edges": [ { "from": 0, "from_port": "mask", "to": 1, "to_port": "mask" } ],
        "inputs":  [ { "name": "frame", "node": 0, "port": "image" } ],
        "outputs": [ { "name": "px", "node": 1, "port": "px" } ],
    }))
    .expect("detect body is valid");
    let detect_tpl =
        GroupTemplate::from_spec("detect", detect_spec.clone(), facs.clone(), g.registry())
            .unwrap();

    // ...gather every camera's frame into one Vector, then MAP the detect body over the lanes.
    // This is the data-parallel fan-out (rayon per lane) — one node that scales to any camera
    // count — instead of unrolling N flat copies of the pipeline. Add a 4th camera → the Map just
    // runs a 4th lane, no graph surgery.
    let gather = g.add(Gather::new::<Image>(centers.len()));
    for (i, &center) in centers.iter().enumerate() {
        let sim = g.add(CameraSim { center, w, h, f });
        g.connect(pt, "point", sim, "point").unwrap();
        g.connect(sim, "frame", gather, &format!("in{i}")).unwrap();
    }
    let map = g.add(Map::group(&detect_tpl));
    g.connect(gather, "items", map, "frame").unwrap();

    let projs = g.add(VecConst {
        items: centers.iter().map(|&c| Proj::camera(c)).collect::<Vec<_>>(),
    });
    let tri = g.add(Triangulate);
    g.connect(projs, "items", tri, "proj").unwrap();
    g.connect(map, "px", tri, "px").unwrap();

    let engine = Mira::compile(&g).expect("tracker scene compiles");
    let mut composites = std::collections::HashMap::new();
    composites.insert(
        map.0,
        crate::CompositeInfo {
            kind: "map".into(),
            branches: vec!["detect".into()],
            count: 0,
            labels: Vec::new(),
        },
    );
    Scene {
        graph: g,
        engine,
        strategies: Vec::new(),
        templates: vec![("detect".into(), detect_spec)],
        composites,
        frames: Vec::new(),
    }
}

/// Diagnostics demo: camera → threshold → blob-count → Probe → Log + LogFmt (exercises the log).
pub fn diagnostics() -> (Graph, Mira) {
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    let cam = g.add(SyntheticCamera {
        w: 64,
        h: 64,
        blobs: vec![(16, 16, 5), (40, 40, 7)],
    });
    let thr = g.add(Threshold);
    let blobs = g.add(BlobCount);
    let probe = g.add(Probe::<u32>::new("blob-count"));
    let logger = g.add(Log::<u32>::warning("vision"));
    let report = g.add(LogFmt::info("vision", "frame had {{count}} blobs").arg::<u32>("count"));

    g.connect(cam, "frame", thr, "image").unwrap();
    g.connect(thr, "mask", blobs, "mask").unwrap();
    g.connect(blobs, "count", probe, "in").unwrap();
    g.connect(probe, "out", logger, "value").unwrap();
    g.connect(probe, "out", report, "count").unwrap();

    let engine = Mira::compile(&g).expect("diagnostics scene compiles");
    (g, engine)
}

/// A robustness showcase: a node that always panics (→ fault, isolated), nodes skipped by the
/// resulting missing input (fault cascade), an intermittent source whose consumers skip on even
/// ticks (skip cascade), and a healthy chain for contrast. Drives the fault/skip visualization.
pub fn robustness() -> (Graph, Mira) {
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    // healthy chain (stays green)
    let c = g.add(Const42);
    let e1 = g.add(EchoI32);
    g.connect(c, "out", e1, "in").unwrap();

    // a faulting node and its downstream (skipped because the bomb produced nothing)
    let bomb = g.add(Bomb);
    let e2 = g.add(EchoI32);
    g.connect(bomb, "out", e2, "in").unwrap();

    // intermittent source → two-stage skip cascade on even ticks
    let odd = g.add(OddOnly);
    let e3 = g.add(EchoI32);
    let e4 = g.add(EchoI32);
    g.connect(odd, "out", e3, "in").unwrap();
    g.connect(e3, "out", e4, "in").unwrap();

    let engine = Mira::compile(&g).expect("robustness scene compiles");
    (g, engine)
}

/// An autotuner showcase: a camera feeds a `Strategy` with two interchangeable, bit-identical
/// detect implementations — a two-pass `Threshold→Centroid` group and a fused `ThresholdCentroid`
/// node. Pyxis benchmarks them on the live hardware and picks the faster verified one.
///
/// Both variants are **data-defined** templates so the strategy is a visible, editable container
/// (double-click / ⛶ / Tab in to see the two implementations as tabs).
pub fn strategy_scene() -> Scene {
    use octans_core::{BodySpec, GroupTemplate, Strategy};
    let (w, h, f) = (64usize, 64usize, 100.0f64);
    let facs = std_factories();
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    let cam = g.add(SyntheticCamera {
        w,
        h,
        blobs: vec![(20, 20, 6), (44, 40, 5)],
    });

    // two-pass: Threshold → Centroid (mask allocated between the passes).
    let two_pass: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.std.threshold", "config": null },
            { "type": "octans.track.centroid", "config": { "w": w, "h": h, "f": f } },
        ],
        "edges": [ { "from": 0, "from_port": "mask", "to": 1, "to_port": "mask" } ],
        "inputs":  [ { "name": "frame", "node": 0, "port": "image" } ],
        "outputs": [ { "name": "px", "node": 1, "port": "px" } ],
    }))
    .unwrap();
    // fused: a single ThresholdCentroid — same Px in one pass, no intermediate mask.
    let fused: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ {
            "type": "octans.track.threshold_centroid",
            "config": { "w": w, "h": h, "f": f, "thr": 128 },
        } ],
        "edges": [],
        "inputs":  [ { "name": "frame", "node": 0, "port": "frame" } ],
        "outputs": [ { "name": "px", "node": 0, "port": "px" } ],
    }))
    .unwrap();

    let two_pass_tpl =
        GroupTemplate::from_spec("two_pass", two_pass.clone(), facs.clone(), g.registry()).unwrap();
    let fused_tpl = GroupTemplate::from_spec("fused", fused.clone(), facs, g.registry()).unwrap();
    let strat = Strategy::builder()
        .group("two_pass", &two_pass_tpl)
        .group("fused", &fused_tpl)
        .build();
    let handle = strat.handle();
    let s = g.add(strat);
    g.connect(cam, "frame", s, "frame").unwrap();
    let log = g.add(Log::<Px>::info("detect"));
    g.connect(s, "px", log, "value").unwrap();

    let engine = Mira::compile(&g).expect("strategy scene compiles");
    let mut composites = std::collections::HashMap::new();
    composites.insert(
        s.0,
        crate::CompositeInfo {
            kind: "strategy".into(),
            branches: vec!["two_pass".into(), "fused".into()],
            count: 0,
            labels: vec!["two-pass".into(), "fused".into()],
        },
    );
    Scene {
        graph: g,
        engine,
        strategies: vec![(s, handle)],
        templates: vec![("two_pass".into(), two_pass), ("fused".into(), fused)],
        composites,
        frames: Vec::new(),
    }
}

/// Compare implementations of the nth Fibonacci number by SPEED: a `Strategy` with two variants
/// that give bit-identical results but do different amounts of work — full Binet
/// `round((φⁿ − ψⁿ)/√5)` (two powers) vs. the shorter `round(φⁿ/√5)` (one power). Open the Pyxis
/// panel and ⏱ Tune to benchmark them on this machine; live-switch the active one with no recompile.
///
/// The two variants are **data-defined** templates (not code-authored closures), so the strategy
/// is a VISIBLE, editable container: double-click / ⛶ / Tab into it to see the branches as tabs and
/// edit either recurrence right on the canvas (was un-openable when built from Rust closures).
pub fn fib_scene() -> Scene {
    use octans_core::{BodySpec, GroupTemplate, Strategy};
    let facs = std_factories();
    let reg = scene_registry();
    let mut g = Graph::new(reg);
    let sqrt5 = 5f64.sqrt();
    let phi = (1.0 + sqrt5) / 2.0;
    let psi = (1.0 - sqrt5) / 2.0;

    // fib(n) = round(φⁿ/√5) — the shorter form (one power; drops ψⁿ, identical after rounding for
    // n ≥ 0). nodes: [0 power, 1 divide, 2 round]; `n` feeds power.b, defaults hold φ and √5.
    let closed: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.math.math", "config": { "op": "power" } },
            { "type": "octans.math.math", "config": { "op": "divide" } },
            { "type": "octans.math.math", "config": { "op": "round" } },
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 1, "to_port": "a" },
            { "from": 1, "from_port": "value", "to": 2, "to_port": "a" },
        ],
        "inputs":  [ { "name": "n", "node": 0, "port": "b" } ],
        "outputs": [ { "name": "fib", "node": 2, "port": "value" } ],
        "defaults": [
            { "node": 0, "port": "a", "value": phi },
            { "node": 1, "port": "b", "value": sqrt5 },
        ],
    }))
    .unwrap();

    // fib(n) = round((φⁿ − ψⁿ)/√5) — exact Binet, two powers + a reroute fan-out of n. nodes:
    // [0 reroute, 1 power(φ), 2 power(ψ), 3 subtract, 4 divide, 5 round].
    let binet: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.core.reroute", "config": { "elem": "octans.f64" } },
            { "type": "octans.math.math", "config": { "op": "power" } },
            { "type": "octans.math.math", "config": { "op": "power" } },
            { "type": "octans.math.math", "config": { "op": "subtract" } },
            { "type": "octans.math.math", "config": { "op": "divide" } },
            { "type": "octans.math.math", "config": { "op": "round" } },
        ],
        "edges": [
            { "from": 0, "from_port": "out",   "to": 1, "to_port": "b" },
            { "from": 0, "from_port": "out",   "to": 2, "to_port": "b" },
            { "from": 1, "from_port": "value", "to": 3, "to_port": "a" },
            { "from": 2, "from_port": "value", "to": 3, "to_port": "b" },
            { "from": 3, "from_port": "value", "to": 4, "to_port": "a" },
            { "from": 4, "from_port": "value", "to": 5, "to_port": "a" },
        ],
        "inputs":  [ { "name": "n", "node": 0, "port": "in" } ],
        "outputs": [ { "name": "fib", "node": 5, "port": "value" } ],
        "defaults": [
            { "node": 1, "port": "a", "value": phi },
            { "node": 2, "port": "a", "value": psi },
            { "node": 4, "port": "b", "value": sqrt5 },
        ],
    }))
    .unwrap();

    // fib(n) ITERATIVELY: a nested Loop runs `n` times over (a, b) → (b, a+b) from (0, 1), so the
    // loop-through `a` ends at fib(n). `n` sets the loop count; the recurrence needs no φ/√5. This
    // is a composite (a Loop) INSIDE a strategy case — Tab in, then into the loop, to see the body.
    let fibstep: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.core.reroute", "config": { "elem": "octans.f64" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
        ],
        "edges": [ { "from": 0, "from_port": "out", "to": 1, "to_port": "b" } ],
        "inputs":  [ { "name": "a", "node": 1, "port": "a" },
                     { "name": "b", "node": 0, "port": "in" } ],
        "outputs": [ { "name": "a", "node": 0, "port": "out" },
                     { "name": "b", "node": 1, "port": "value" } ],
    }))
    .unwrap();
    let iterative: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.convert.float_to_int", "config": null },
            { "type": "octans.core.loop", "config": { "branches": ["fibstep"], "count": 25 } },
            { "type": "octans.math.value", "config": { "value": 0.0 } },
            { "type": "octans.math.value", "config": { "value": 1.0 } },
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 1, "to_port": "count" },
            { "from": 2, "from_port": "value", "to": 1, "to_port": "a" },
            { "from": 3, "from_port": "value", "to": 1, "to_port": "b" },
        ],
        "inputs":  [ { "name": "n", "node": 0, "port": "value" } ],
        "outputs": [ { "name": "fib", "node": 1, "port": "a" } ],
    }))
    .unwrap();

    // All variants (and the nested loop) lower through composite-AWARE factories so `iterative`'s
    // Loop node builds from `fibstep`.
    let templates: Vec<(String, BodySpec)> = vec![
        ("closed".into(), closed),
        ("binet".into(), binet),
        ("iterative".into(), iterative),
        ("fibstep".into(), fibstep),
    ];
    let cfacs = std::sync::Arc::new(crate::OctansApp::composite_factories(&templates, facs));
    let tpl = |name: &str| {
        let (n, s) = templates.iter().find(|(t, _)| t == name).unwrap();
        GroupTemplate::from_spec(n, s.clone(), cfacs.clone(), g.registry()).unwrap()
    };
    let strat = Strategy::builder()
        .group("closed", &tpl("closed"))
        .group("binet", &tpl("binet"))
        .group("iterative", &tpl("iterative"))
        .build();
    let handle = strat.handle();
    let s = g.add(strat);
    let n = g.add(FloatValue { value: 25.0 });
    g.connect(n, "value", s, "n").unwrap();
    let report = g.add(Log::<f64>::info("fib"));
    g.connect(s, "fib", report, "value").unwrap();

    let engine = Mira::compile(&g).expect("fib scene compiles");
    let mut composites = std::collections::HashMap::new();
    composites.insert(
        s.0,
        crate::CompositeInfo {
            kind: "strategy".into(),
            branches: vec!["closed".into(), "binet".into(), "iterative".into()],
            count: 0,
            labels: vec!["closed".into(), "binet".into(), "iterative".into()],
        },
    );
    Scene {
        graph: g,
        engine,
        strategies: vec![(s, handle)],
        templates,
        composites,
        frames: Vec::new(),
    }
}

/// A tour of the math/logic library: `Time → ×0.15 → sin → MapRange[60..200] → byte` animates a
/// camera's threshold, so the blob count pulses over time (watch it in the log + sparklines).
pub fn playground() -> (Graph, Mira) {
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    let cam = g.add(SyntheticCamera {
        w: 64,
        h: 64,
        blobs: vec![(20, 20, 6), (44, 40, 5), (32, 52, 4)],
    });

    // sin(time × 0.15) remapped from [-1, 1] to a byte threshold range [60, 200]
    let t = g.add(Time);
    let freq = g.add(FloatValue { value: 0.15 });
    let scaled = g.add(Math {
        op: "multiply".into(),
    });
    let sin = g.add(Math { op: "sin".into() });
    let mr = g.add(MapRange { clamp: true });
    let (neg1, pos1) = (
        g.add(FloatValue { value: -1.0 }),
        g.add(FloatValue { value: 1.0 }),
    );
    let (lo, hi) = (
        g.add(FloatValue { value: 60.0 }),
        g.add(FloatValue { value: 200.0 }),
    );
    let to_byte = g.add(FloatToByte);
    g.connect(t, "value", scaled, "a").unwrap();
    g.connect(freq, "value", scaled, "b").unwrap();
    g.connect(scaled, "value", sin, "a").unwrap();
    g.connect(sin, "value", mr, "value").unwrap();
    g.connect(neg1, "value", mr, "from_min").unwrap();
    g.connect(pos1, "value", mr, "from_max").unwrap();
    g.connect(lo, "value", mr, "to_min").unwrap();
    g.connect(hi, "value", mr, "to_max").unwrap();
    g.connect(mr, "value", to_byte, "value").unwrap();

    // the animated threshold drives detection; the count is logged each tick
    let thr = g.add(Threshold);
    let blobs = g.add(BlobCount);
    let report = g.add(
        LogFmt::info("playground", "thr {{thr}} → {{count}} blobs")
            .arg::<u8>("thr")
            .arg::<u32>("count"),
    );
    g.connect(cam, "frame", thr, "image").unwrap();
    g.connect(to_byte, "value", thr, "thr").unwrap();
    g.connect(thr, "mask", blobs, "mask").unwrap();
    g.connect(to_byte, "value", report, "thr").unwrap();
    g.connect(blobs, "count", report, "count").unwrap();

    let engine = Mira::compile(&g).expect("playground scene compiles");
    (g, engine)
}

/// 🔀 BranchSwitch demo: a camera runs through an INVERT branch or a BLUR branch, chosen by a
/// math chain (`floor(t/4) mod 2`) — the branch flips every 4 ticks. Open the switch (⛶ or
/// double-click) to see the branches as tabs; the live one is dotted.
pub fn branches() -> Scene {
    use octans_core::{BodySpec, BranchSwitch, GroupTemplate, Value};
    let facs = std_factories();
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    let body = |ty: &str, cfg: serde_json::Value| -> BodySpec {
        serde_json::from_value(serde_json::json!({
            "nodes": [ { "type": ty, "config": cfg } ],
            "edges": [],
            "inputs":  [ { "name": "image_0", "node": 0, "port": "image" } ],
            "outputs": [ { "name": "image_0", "node": 0, "port": "image" } ],
        }))
        .unwrap()
    };
    let invert_t = body("octans.image.invert", serde_json::Value::Null);
    let blur_t = body("octans.image.box_blur", serde_json::json!({ "radius": 3 }));
    let ta =
        GroupTemplate::from_spec("invert_t", invert_t.clone(), facs.clone(), g.registry()).unwrap();
    let tb = GroupTemplate::from_spec("blur_t", blur_t.clone(), facs, g.registry()).unwrap();
    let sw = BranchSwitch::builder()
        .group("invert_t", &ta)
        .group("blur_t", &tb)
        .build();

    let cam = g.add(SyntheticCamera {
        w: 64,
        h: 64,
        blobs: vec![(20, 20, 6), (44, 40, 5)],
    });
    let t = g.add(Time);
    let div = g.add(Math {
        op: "divide".into(),
    });
    let flo = g.add(Math { op: "floor".into() });
    let md = g.add(Math {
        op: "modulo".into(),
    });
    let toi = g.add(FloatToInt);
    let swn = g.add(sw);
    let report = g.add(
        LogFmt::info("branches", "tick {{t}} → branch {{b}}")
            .arg::<f64>("t")
            .arg::<u32>("b"),
    );
    g.set_input_default(div, "b", Value::new(4.0f64)).unwrap();
    g.set_input_default(md, "b", Value::new(2.0f64)).unwrap();
    g.connect(t, "value", div, "a").unwrap();
    g.connect(div, "value", flo, "a").unwrap();
    g.connect(flo, "value", md, "a").unwrap();
    g.connect(md, "value", toi, "value").unwrap();
    g.connect(toi, "value", swn, "select").unwrap();
    g.connect(cam, "frame", swn, "image_0").unwrap();
    g.connect(t, "value", report, "t").unwrap();
    g.connect(toi, "value", report, "b").unwrap();

    let engine = Mira::compile(&g).expect("branches scene compiles");
    let mut composites = std::collections::HashMap::new();
    composites.insert(
        swn.0,
        crate::CompositeInfo {
            kind: "branch_switch".into(),
            branches: vec!["invert_t".into(), "blur_t".into()],
            count: 0,
            labels: vec!["invert".into(), "blur".into()],
        },
    );
    Scene {
        graph: g,
        engine,
        strategies: Vec::new(),
        templates: vec![("invert_t".into(), invert_t), ("blur_t".into(), blur_t)],
        composites,
        frames: Vec::new(),
    }
}

/// 🔁 Loops & feedback demo: a Fibonacci repeat zone (TWO loop-through values), an accumulator
/// driven by the implicit loop `index` (Σ 0..5 = 10), an inlined group instance drawn as a FRAME,
/// and a z⁻¹ feedback
/// counter — all logged each tick.
pub fn loops() -> Scene {
    use octans_core::{BodySpec, GroupTemplate, Loop, TypeSpec, Value};
    let facs = std_factories();
    let reg = scene_registry();
    let mut g = Graph::new(reg);

    // (a, b) → (a+b, a): boundary pairs a↔s, b↔t after name sorting.
    let fib: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.math.math", "config": { "op": "add" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 2, "to_port": "a" },
            { "from": 1, "from_port": "value", "to": 2, "to_port": "b" },
        ],
        "inputs":  [ { "name": "a", "node": 0, "port": "a" },
                     { "name": "b", "node": 1, "port": "a" } ],
        "outputs": [ { "name": "s", "node": 2, "port": "value" },
                     { "name": "t", "node": 0, "port": "value" } ],
    }))
    .unwrap();
    // acc' = acc + iteration, using the IMPLICIT loop index: the body input named `index` is fed
    // the iteration each pass (no separate LoopIndex node) — Blender's Repeat "Iteration" socket.
    let acc: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ { "type": "octans.math.math", "config": { "op": "add" } } ],
        "edges": [],
        "inputs":  [ { "name": "acc", "node": 0, "port": "a" },
                     { "name": "index", "node": 0, "port": "b" } ],
        "outputs": [ { "name": "acc_out", "node": 0, "port": "value" } ],
    }))
    .unwrap();
    let fib_tpl = GroupTemplate::from_spec("fib", fib.clone(), facs.clone(), g.registry()).unwrap();
    let acc_tpl = GroupTemplate::from_spec("acc", acc.clone(), facs.clone(), g.registry()).unwrap();

    let one_a = g.add(FloatValue { value: 1.0 });
    let one_b = g.add(FloatValue { value: 1.0 });
    let fibl = g.add(Loop::group(3, &fib_tpl));
    g.connect(one_a, "value", fibl, "a").unwrap();
    g.connect(one_b, "value", fibl, "b").unwrap();

    let zero = g.add(FloatValue { value: 0.0 });
    let accl = g.add(Loop::group(5, &acc_tpl));
    g.connect(zero, "value", accl, "acc").unwrap();

    // the same fib body, inlined as a GROUP — drawn as a labeled frame on the canvas
    let before = g.node_count();
    let inst = g.add_group(&fib_tpl).unwrap();
    let members: Vec<usize> = (before..g.node_count()).collect();
    let (ia, pa) = inst.input("a");
    let (ib, pb) = inst.input("b");
    g.connect(one_a, "value", ia, pa).unwrap();
    g.connect(one_b, "value", ib, pb).unwrap();

    // z⁻¹ feedback counter: reader → +1 → writer
    let (reader, writer) = g.add_feedback(TypeSpec::scalar("octans.f64"), Value::new(0.0f64));
    let inc = g.add(Math { op: "add".into() });
    g.set_input_default(inc, "b", Value::new(1.0f64)).unwrap();
    g.connect(reader, "value", inc, "a").unwrap();
    g.connect(inc, "value", writer, "value").unwrap();

    let report = g.add(
        LogFmt::info("loops", "fib={{s}}  Σidx={{x}}  counter={{c}}")
            .arg::<f64>("s")
            .arg::<f64>("x")
            .arg::<f64>("c"),
    );
    g.connect(fibl, "s", report, "s").unwrap();
    g.connect(accl, "acc_out", report, "x").unwrap();
    g.connect(reader, "value", report, "c").unwrap();

    let engine = Mira::compile(&g).expect("loops scene compiles");
    let mut composites = std::collections::HashMap::new();
    composites.insert(
        fibl.0,
        crate::CompositeInfo {
            kind: "loop".into(),
            branches: vec!["fib".into()],
            count: 3,
            labels: Vec::new(),
        },
    );
    composites.insert(
        accl.0,
        crate::CompositeInfo {
            kind: "loop".into(),
            branches: vec!["acc".into()],
            count: 5,
            labels: Vec::new(),
        },
    );
    Scene {
        graph: g,
        engine,
        strategies: Vec::new(),
        templates: vec![("fib".into(), fib), ("acc".into(), acc)],
        composites,
        frames: vec![("fib".into(), members)],
    }
}

// --- tiny demo nodes for the robustness scene ---

struct Const42;
impl Node for Const42 {
    fn node_type(&self) -> &'static str {
        "demo.const42"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", i32::type_spec())]
    }
    fn process(&self, _c: &Context, _l: &mut dyn Any, _i: &Inputs, o: &mut Outputs) {
        o.set("out", 42i32);
    }
}

struct Bomb;
impl Node for Bomb {
    fn node_type(&self) -> &'static str {
        "demo.bomb"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", i32::type_spec())]
    }
    fn process(&self, _c: &Context, _l: &mut dyn Any, _i: &Inputs, _o: &mut Outputs) {
        panic!("boom (intentional: demonstrates fault isolation)");
    }
}

struct OddOnly;
impl Node for OddOnly {
    fn node_type(&self) -> &'static str {
        "demo.odd_only"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", i32::type_spec())]
    }
    fn process(&self, c: &Context, _l: &mut dyn Any, _i: &Inputs, o: &mut Outputs) {
        if c.tick() % 2 == 1 {
            o.set("out", 1i32);
        }
    }
}

struct EchoI32;
impl Node for EchoI32 {
    fn node_type(&self) -> &'static str {
        "demo.echo"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("in", i32::type_spec())]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", i32::type_spec())]
    }
    fn process(&self, _c: &Context, _l: &mut dyn Any, i: &Inputs, o: &mut Outputs) {
        o.set_value("out", i.value("in").clone());
    }
}

/// A tour of the three body-running composites, each ending in a Log line you can watch — all
/// editable containers (Tab in to see the body). No tricks: every loop-through value is meaningful.
///
/// - **LOOP** — iterative Fibonacci as a *bounded* zone: TWO loop-through values `(a, b) → (a+b, a)`
///   seeded `(1, 1)`, run 10× → `a = fib`. (No portal, no switch, no LoopIndex node — the state IS
///   the loop-through pair, so there's nothing to "trick".)
/// - **SIM** — a counter whose state *persists across ticks*: `s' = s + 1`, seed 0 → 1, 2, 3, …
/// - **MAP** — square each element of `[2, 3, 4]` in parallel, split back out to read the lanes.
pub fn examples() -> Scene {
    use octans_core::{BodySpec, GroupTemplate, Loop, Map, Scatter, SimZone};
    let facs = std_factories();
    let mut g = Graph::new(scene_registry());
    let mut templates: Vec<(String, BodySpec)> = Vec::new();
    let mut composites = std::collections::HashMap::new();

    // --- LOOP: (a, b) -> (a + b, a). add0=a (b defaults 0), add1=b, add2=a+b; a↔add2, b↔add0. ---
    let fib: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.math.math", "config": { "op": "add" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 2, "to_port": "a" },
            { "from": 1, "from_port": "value", "to": 2, "to_port": "b" },
        ],
        "inputs":  [ { "name": "a", "node": 0, "port": "a" },
                     { "name": "b", "node": 1, "port": "a" } ],
        "outputs": [ { "name": "a", "node": 2, "port": "value" },
                     { "name": "b", "node": 0, "port": "value" } ],
    }))
    .unwrap();
    let fib_tpl = GroupTemplate::from_spec("fib", fib.clone(), facs.clone(), g.registry()).unwrap();
    templates.push(("fib".into(), fib));
    let (sa, sb) = (
        g.add(FloatValue { value: 1.0 }),
        g.add(FloatValue { value: 1.0 }),
    );
    let floop = g.add(Loop::group(10, &fib_tpl));
    g.connect(sa, "value", floop, "a").unwrap();
    g.connect(sb, "value", floop, "b").unwrap();
    let flog = g.add(LogFmt::info("loop", "fib(iter) = {{f}}").arg::<f64>("f"));
    g.connect(floop, "a", flog, "f").unwrap();
    composites.insert(
        floop.0,
        crate::CompositeInfo {
            kind: "loop".into(),
            branches: vec!["fib".into()],
            count: 10,
            labels: Vec::new(),
        },
    );

    // --- SIM: s' = s + 1 (b defaults 1), state persists across ticks. ---
    let counter: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ { "type": "octans.math.math", "config": { "op": "add" } } ],
        "edges": [],
        "inputs":  [ { "name": "s", "node": 0, "port": "a" } ],
        "outputs": [ { "name": "s", "node": 0, "port": "value" } ],
        "defaults": [ { "node": 0, "port": "b", "value": 1.0 } ],
    }))
    .unwrap();
    let counter_tpl =
        GroupTemplate::from_spec("counter", counter.clone(), facs.clone(), g.registry()).unwrap();
    templates.push(("counter".into(), counter));
    let s0 = g.add(FloatValue { value: 0.0 });
    let sim = g.add(SimZone::group(&counter_tpl));
    g.connect(s0, "value", sim, "s").unwrap();
    let slog = g.add(LogFmt::info("sim", "tick count = {{c}}").arg::<f64>("c"));
    g.connect(sim, "s", slog, "c").unwrap();
    composites.insert(
        sim.0,
        crate::CompositeInfo {
            kind: "sim".into(),
            branches: vec!["counter".into()],
            count: 0,
            labels: Vec::new(),
        },
    );

    // --- MAP: x -> x*x over each lane (reroute fans x into both multiply inputs). ---
    let square: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.core.reroute", "config": { "elem": "octans.f64" } },
            { "type": "octans.math.math", "config": { "op": "multiply" } },
        ],
        "edges": [
            { "from": 0, "from_port": "out", "to": 1, "to_port": "a" },
            { "from": 0, "from_port": "out", "to": 1, "to_port": "b" },
        ],
        "inputs":  [ { "name": "x", "node": 0, "port": "in" } ],
        "outputs": [ { "name": "x2", "node": 1, "port": "value" } ],
    }))
    .unwrap();
    let square_tpl =
        GroupTemplate::from_spec("square", square.clone(), facs, g.registry()).unwrap();
    templates.push(("square".into(), square));
    let items = g.add(VecConst::<f64> {
        items: vec![2.0, 3.0, 4.0],
    });
    let map = g.add(Map::group(&square_tpl));
    g.connect(items, "items", map, "x").unwrap();
    let scat = g.add(Scatter::new::<f64>(3));
    g.connect(map, "x2", scat, "items").unwrap();
    let mlog = g.add(
        LogFmt::info("map", "[2,3,4]² = {{a}} {{b}} {{c}}")
            .arg::<f64>("a")
            .arg::<f64>("b")
            .arg::<f64>("c"),
    );
    g.connect(scat, "out0", mlog, "a").unwrap();
    g.connect(scat, "out1", mlog, "b").unwrap();
    g.connect(scat, "out2", mlog, "c").unwrap();
    composites.insert(
        map.0,
        crate::CompositeInfo {
            kind: "map".into(),
            branches: vec!["square".into()],
            count: 0,
            labels: Vec::new(),
        },
    );

    let engine = Mira::compile(&g).expect("examples scene compiles");
    Scene {
        graph: g,
        engine,
        strategies: Vec::new(),
        templates,
        composites,
        frames: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every scene's graph registry knows the tracking types, so a `Pt3` wire (CombineXYZ →
    /// CameraSim.point) connects instead of failing with `UnregisteredType`.
    #[test]
    fn every_scene_accepts_a_tracking_type_wire() {
        for kind in SceneKind::ALL {
            let mut app = crate::OctansApp::from_scene(kind);
            let c = app
                .add_node_from_catalog("octans.vector.combine_xyz")
                .expect("combine_xyz in catalog");
            let cam = app
                .add_node_from_catalog("octans.track.camera_sim")
                .expect("camera_sim in catalog");
            assert!(
                app.graph.can_connect(c, "vector", cam, "point").is_ok(),
                "{}: Pt3 wire rejected: {:?}",
                kind.label(),
                app.graph.can_connect(c, "vector", cam, "point")
            );
        }
    }

    #[test]
    fn graph_scenes_compile_and_tick_headlessly() {
        for kind in [
            SceneKind::Tracker,
            SceneKind::Diagnostics,
            SceneKind::Strategy,
            SceneKind::Branches,
            SceneKind::Loops,
        ] {
            let mut s = kind.build();
            assert!(s.graph.node_count() > 0);
            for _ in 0..3 {
                let tick = s.engine.run_tick(&s.graph);
                assert!(tick.ok(), "{} faulted: {:?}", kind.label(), tick.faults);
            }
        }
    }

    /// The Map-based tracker fans `detect` over the camera frames and still recovers the tracked
    /// 3D point (near the MovingPoint's start `[0,0,5]`) via triangulation.
    #[test]
    fn tracker_map_recovers_the_point() {
        let mut s = SceneKind::Tracker.build();
        // one Map node backs the per-camera detect body
        assert_eq!(s.composites.len(), 1);
        assert!(s.composites.values().all(|c| c.kind == "map"));
        let tri = s
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.track.triangulate")
            .map(|(id, _)| id)
            .expect("triangulate node");
        let t = s.engine.run_tick(&s.graph);
        assert!(t.ok(), "tracker ticked without fault");
        let p = t
            .output(tri, "point")
            .and_then(|v| v.downcast_ref::<octans_nodes::Pt3>())
            .expect("triangulated point");
        // camera geometry recovers roughly the start point (z≈5, x/y≈0) on tick 1
        assert!((p.0[2] - 5.0).abs() < 0.5, "z recovered ~5: {:?}", p.0);
        assert!(
            p.0[0].abs() < 0.5 && p.0[1].abs() < 0.5,
            "x,y ~0: {:?}",
            p.0
        );
    }

    /// The examples scene: loop computes fib iteratively, sim persists + increments across ticks,
    /// map squares each lane. Each is an editable composite (kind registered).
    #[test]
    fn examples_scene_loop_sim_map_all_compute() {
        let mut s = SceneKind::Examples.build();
        let node_by_type = |s: &Scene, ty: &str| {
            s.graph
                .nodes()
                .find(|(_, n)| n.node_type() == ty)
                .map(|(id, _)| id)
        };
        let floop = node_by_type(&s, "octans.core.loop").unwrap();
        let sim = node_by_type(&s, "octans.core.sim").unwrap();
        let map = node_by_type(&s, "octans.core.map").unwrap();
        // composite metadata is registered (all three are editable containers)
        assert_eq!(s.composites[&floop.0].kind, "loop");
        assert_eq!(s.composites[&sim.0].kind, "sim");
        assert_eq!(s.composites[&map.0].kind, "map");

        // tick 1
        let t1 = s.engine.run_tick(&s.graph);
        assert!(t1.ok(), "{:?}", t1.faults);
        // LOOP: (1,1) → 10× (a,b)->(a+b,a) → a = fib(12) = 144
        assert_eq!(tick_out_f64(&t1, floop, "a"), Some(144.0), "iterative fib");
        // SIM: seed 0, s' = s+1 → 1 on the first tick
        assert_eq!(tick_out_f64(&t1, sim, "s"), Some(1.0), "sim tick 1");
        // MAP: [2,3,4] squared → the vector output has [4,9,16]
        let squared: Option<Vec<f64>> = t1.output(map, "x2").and_then(|v| {
            v.downcast_ref::<Vec<octans_core::Value>>().map(|vs| {
                vs.iter()
                    .filter_map(|e| e.downcast_ref::<f64>().copied())
                    .collect()
            })
        });
        assert_eq!(squared, Some(vec![4.0, 9.0, 16.0]), "map squared each lane");

        // SIM persists across ticks: 2, 3 on the next ticks (loop stays 144, deterministic)
        assert_eq!(
            tick_out_f64(&s.engine.run_tick(&s.graph), sim, "s"),
            Some(2.0)
        );
        let t3 = s.engine.run_tick(&s.graph);
        assert_eq!(
            tick_out_f64(&t3, sim, "s"),
            Some(3.0),
            "sim persists across ticks"
        );
        assert_eq!(
            tick_out_f64(&t3, floop, "a"),
            Some(144.0),
            "loop is deterministic per tick"
        );
    }

    #[test]
    fn strategy_scene_exposes_a_tunable_handle() {
        let mut s = SceneKind::Strategy.build();
        assert_eq!(s.strategies.len(), 1);
        let (node, handle) = s.strategies[0].clone();
        assert_eq!(handle.variant_count(), 2);
        let res = s.engine.tune(
            &s.graph,
            &[(node, handle)],
            octans_core::TuneConfig {
                warmup: 1,
                trials: 2,
            },
        );
        assert_eq!(res.len(), 1);
        assert!(
            res[0].rejected.is_empty(),
            "the two variants are equivalent"
        );
    }

    #[test]
    fn fib_scene_computes_and_is_tunable() {
        let mut s = SceneKind::Fib.build();
        assert_eq!(s.strategies.len(), 1);
        // editor metadata so the strategy is a VISIBLE, openable container (was code-authored,
        // hence un-openable): three variant templates (+ the nested fibstep loop body) and the
        // composite registration as a strategy.
        assert_eq!(
            s.templates.len(),
            4,
            "closed/binet/iterative + fibstep loop body"
        );
        let info = s.composites.values().next().expect("one composite");
        assert_eq!(info.kind, "strategy");
        assert_eq!(info.branches, vec!["closed", "binet", "iterative"]);
        let (node, handle) = s.strategies[0].clone();
        assert_eq!(
            handle.variant_count(),
            3,
            "closed / binet / iterative — three fib implementations to compare"
        );
        let t = s.engine.run_tick(&s.graph);
        let fib = tick_out_f64(&t, node, "fib").expect("fib output");
        assert_eq!(
            fib, 75025.0,
            "fib(25) = 75025 (closed variant, the reference)"
        );
        // all three variants give the same result → the tuner rejects none (incl. the iterative
        // nested-loop variant, proving the nested composite computes the same fib)
        let res = s.engine.tune(
            &s.graph,
            &[(node, handle)],
            octans_core::TuneConfig {
                warmup: 1,
                trials: 2,
            },
        );
        assert!(
            res[0].rejected.is_empty(),
            "both fib variants are equivalent"
        );
    }

    /// The incremental Tuner steps one tick at a time to the same result as the one-shot tune,
    /// and its progress fraction climbs from 0 to 1.
    #[test]
    fn tuner_steps_incrementally_to_completion() {
        let mut s = SceneKind::Fib.build();
        let cfg = octans_core::TuneConfig {
            warmup: 1,
            trials: 2,
        };
        let mut t = octans_core::Tuner::new(&s.strategies, cfg);
        assert_eq!(t.frac(), 0.0, "no ticks done yet");
        let mut steps = 0;
        while !t.step(&mut s.engine, &s.graph) {
            steps += 1;
            assert!(steps < 100_000, "terminates");
        }
        assert!((t.frac() - 1.0).abs() < 1e-6, "progress reaches 100%");
        let results = t.into_results();
        assert_eq!(results.len(), 1);
        assert!(
            results[0].rejected.is_empty(),
            "all three fib variants verify"
        );
    }

    #[test]
    fn robustness_scene_produces_faults_and_skips() {
        // Silence the intentional Bomb panic during the test.
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let mut s = SceneKind::Robustness.build();
        let _ = s.engine.run_tick(&s.graph); // tick 1 is odd; run one to land on tick 2 (even)
        let t2 = s.engine.run_tick(&s.graph);
        std::panic::set_hook(prev);

        assert_eq!(t2.faults.len(), 1, "the bomb faults");
        // bomb's consumer + the intermittent cascade skip on the even tick
        assert!(!t2.skipped.is_empty(), "skips cascade");
    }

    fn tick_out_f64(tick: &octans_core::Tick, node: NodeId, port: &str) -> Option<f64> {
        tick.outputs().find_map(|(n, p, v)| {
            (n == node && p == port)
                .then_some(v)
                .and_then(|v| v.downcast_ref::<f64>().copied())
        })
    }

    #[test]
    fn branches_scene_switches_branch_every_four_ticks() {
        let mut s = SceneKind::Branches.build();
        // metadata the editor consumes: templates + the composite registration (tabs/⛶/zones)
        assert_eq!(s.templates.len(), 2);
        let info = s.composites.values().next().expect("one composite");
        assert_eq!(info.kind, "branch_switch");
        assert_eq!(info.branches, vec!["invert_t", "blur_t"]);

        let (sw, _) = s
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.branch_switch")
            .unwrap();
        let feeder = s
            .graph
            .edges()
            .find(|e| e.to == sw && e.to_port == "select")
            .map(|e| (e.from, e.from_port))
            .expect("select is wired");
        let select_of = |tick: &octans_core::Tick| -> u32 {
            tick.outputs()
                .find_map(|(n, p, v)| {
                    (n == feeder.0 && p == feeder.1).then(|| *v.downcast_ref::<u32>().unwrap())
                })
                .unwrap()
        };

        // floor(t/4) mod 2 with the clock starting at 1: ticks 1..=3 → branch 0, tick 5 → branch 1
        let t1 = s.engine.run_tick(&s.graph);
        assert!(t1.ok(), "{:?}", t1.faults);
        assert_eq!(select_of(&t1), 0);
        for _ in 0..3 {
            s.engine.run_tick(&s.graph);
        }
        let t5 = s.engine.run_tick(&s.graph);
        assert_eq!(select_of(&t5), 1, "branch flips after 4 ticks");
    }

    #[test]
    fn loops_scene_fibs_accumulates_and_counts() {
        let mut s = SceneKind::Loops.build();
        assert_eq!(s.templates.len(), 2, "fib + acc templates");
        assert_eq!(s.composites.len(), 2, "two loop composites");
        assert!(s.composites.values().all(|i| i.kind == "loop"));
        assert_eq!(s.frames.len(), 1, "the inlined fib group draws a frame");
        assert_eq!(s.graph.feedbacks().count(), 1, "the feedback counter");

        let loops: Vec<NodeId> = s
            .graph
            .nodes()
            .filter(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .collect();
        assert_eq!(loops.len(), 2);
        let (reader, _, _) = s.graph.feedbacks().next().unwrap();

        let t1 = s.engine.run_tick(&s.graph);
        assert!(t1.ok(), "{:?}", t1.faults);
        // fib: 3 iterations of (a,b)→(a+b,a) from (1,1) → s=5
        let fib_s: Vec<f64> = loops
            .iter()
            .filter_map(|&l| tick_out_f64(&t1, l, "s"))
            .collect();
        assert_eq!(fib_s, vec![5.0]);
        // implicit-index accumulator: Σ 0..5 = 10
        let acc: Vec<f64> = loops
            .iter()
            .filter_map(|&l| tick_out_f64(&t1, l, "acc_out"))
            .collect();
        assert_eq!(acc, vec![10.0]);
        // feedback counter: the reader emits last tick's value → 0, 1, 2
        assert_eq!(tick_out_f64(&t1, reader, "value"), Some(0.0));
        let t2 = s.engine.run_tick(&s.graph);
        assert_eq!(tick_out_f64(&t2, reader, "value"), Some(1.0));
        let t3 = s.engine.run_tick(&s.graph);
        assert_eq!(tick_out_f64(&t3, reader, "value"), Some(2.0));
    }

    #[test]
    fn diagnostics_emits_log_lines() {
        let mut s = SceneKind::Diagnostics.build();
        let tick = s.engine.run_tick(&s.graph);
        assert!(
            !tick.diagnostics.is_empty(),
            "diagnostics scene should log each tick"
        );
    }
}
