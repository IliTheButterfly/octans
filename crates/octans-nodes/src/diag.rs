//! Diagnostics nodes — the engine's observability layer.
//!
//! [`Log`] turns a value into a severity-tagged [`Diagnostic`](octans_core::Diagnostic) message
//! each tick; [`Probe`] is a transparent tap you drop on any edge to record the value flowing
//! through it (and pass it along unchanged). Both emit onto the [`Tick`](octans_core::Tick)'s
//! `diagnostics`, so they're inspectable headlessly today and feed a log view once there's a UI.
//!
//! Both are generic over the value type and require `Debug` (to render the message), so they're
//! hand-written `Node` impls rather than `#[node]` (which doesn't do generics yet).

use octans_core::{
    Context, Inputs, LogLevel, Node, Outputs, PortSpec, RegisteredType, TypeSpec, Value,
};
use std::any::Any;
use std::fmt::Debug;
use std::marker::PhantomData;

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

pub(crate) fn level_str(l: LogLevel) -> &'static str {
    match l {
        LogLevel::Error => "error",
        LogLevel::Warning => "warning",
        LogLevel::Info => "info",
    }
}

pub(crate) fn level_of(s: &str) -> LogLevel {
    match s {
        "error" => LogLevel::Error,
        "warning" => LogLevel::Warning,
        _ => LogLevel::Info,
    }
}

/// Instantiate a generic diag node for a primitive element id (how the serde factories cross the
/// runtime-string → compile-time-type gap). `None` for non-primitive ids.
macro_rules! for_prims {
    ($elem:expr, $mk:ident) => {
        match $elem {
            "octans.bool" => Some($mk!(bool)),
            "octans.i32" => Some($mk!(i32)),
            "octans.i64" => Some($mk!(i64)),
            "octans.u8" => Some($mk!(u8)),
            "octans.u16" => Some($mk!(u16)),
            "octans.u32" => Some($mk!(u32)),
            "octans.u64" => Some($mk!(u64)),
            "octans.f32" => Some($mk!(f32)),
            "octans.f64" => Some($mk!(f64)),
            _ => None,
        }
    };
}

/// A `Log` over a primitive element id, for deserialization.
pub fn log_dyn(elem: &str, level: LogLevel, source: &str) -> Option<Box<dyn Node>> {
    macro_rules! mk {
        ($t:ty) => {
            Box::new(Log::<$t>::new(level, source)) as Box<dyn Node>
        };
    }
    for_prims!(elem, mk)
}

/// A `Probe` over a primitive element id, for deserialization.
pub fn probe_dyn(elem: &str, label: &str, level: LogLevel) -> Option<Box<dyn Node>> {
    macro_rules! mk {
        ($t:ty) => {
            Box::new(Probe::<$t>::new(label).at(level)) as Box<dyn Node>
        };
    }
    for_prims!(elem, mk)
}

fn render_for(elem: &str) -> Option<Render> {
    macro_rules! mk {
        ($t:ty) => {
            render_dbg::<$t> as Render
        };
    }
    for_prims!(elem, mk)
}

fn render_opaque(_: &Value) -> String {
    "<value>".into()
}

/// A sink that logs its input value at a fixed severity each tick, tagged with `source`.
///
/// Wire any value into `value`; every tick it produces a `Debug`-rendered
/// [`Diagnostic`](octans_core::Diagnostic) at `level`. As a sink it has no output; if its input
/// is absent on a tick (the upstream skipped) it simply logs nothing that tick.
pub struct Log<T> {
    level: LogLevel,
    source: String,
    _pd: PhantomData<fn() -> T>,
}

impl<T: RegisteredType + Debug> Log<T> {
    pub fn new(level: LogLevel, source: impl Into<String>) -> Self {
        Self {
            level,
            source: source.into(),
            _pd: PhantomData,
        }
    }

    /// Shorthand constructors.
    pub fn error(source: impl Into<String>) -> Self {
        Self::new(LogLevel::Error, source)
    }
    pub fn warning(source: impl Into<String>) -> Self {
        Self::new(LogLevel::Warning, source)
    }
    pub fn info(source: impl Into<String>) -> Self {
        Self::new(LogLevel::Info, source)
    }
}

impl<T: RegisteredType + Debug> Node for Log<T> {
    fn node_type(&self) -> &'static str {
        "octans.diag.log"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "level": level_str(self.level),
            "source": self.source,
            "elem": T::type_spec().id,
        })
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(octans_core::ParamSchema {
            fields: vec![
                octans_core::ParamField {
                    name: "level",
                    doc: "Severity of the emitted diagnostics.",
                    kind: octans_core::ParamKind::Enum {
                        options: vec!["error", "warning", "info"],
                    },
                },
                octans_core::ParamField {
                    name: "source",
                    doc: "Label the log lines are tagged with.",
                    kind: octans_core::ParamKind::Text,
                },
                octans_core::ParamField {
                    name: "elem",
                    doc: "Type of the value port.",
                    kind: octans_core::ParamKind::TypeId,
                },
            ],
        })
    }

    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("value", T::type_spec())]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn process(&self, ctx: &Context, _l: &mut dyn Any, inputs: &Inputs, _o: &mut Outputs) {
        let v = inputs.get::<T>("value");
        ctx.log(self.level, self.source.clone(), format!("{v:?}"));
    }
}

/// A transparent tap: passes `in` straight through to `out` unchanged, and records the value it
/// saw as an [`Info`](octans_core::LogLevel::Info) (configurable) diagnostic labelled `label`.
///
/// Drop a `Probe` on any edge to inspect a graph mid-pipeline without rewiring; remove it and the
/// dataflow is identical. Because it's a pass-through, downstream nodes still receive the value.
pub struct Probe<T> {
    label: String,
    level: LogLevel,
    _pd: PhantomData<fn() -> T>,
}

impl<T: RegisteredType + Clone + Debug> Probe<T> {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            level: LogLevel::Info,
            _pd: PhantomData,
        }
    }

    /// Record at a specific severity (default is `Info`).
    pub fn at(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }
}

impl<T: RegisteredType + Clone + Debug> Node for Probe<T> {
    fn node_type(&self) -> &'static str {
        "octans.diag.probe"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "label": self.label,
            "level": level_str(self.level),
            "elem": T::type_spec().id,
        })
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(octans_core::ParamSchema {
            fields: vec![
                octans_core::ParamField {
                    name: "label",
                    doc: "Label the recorded values are tagged with.",
                    kind: octans_core::ParamKind::Text,
                },
                octans_core::ParamField {
                    name: "level",
                    doc: "Severity the tap records at.",
                    kind: octans_core::ParamKind::Enum {
                        options: vec!["error", "warning", "info"],
                    },
                },
                octans_core::ParamField {
                    name: "elem",
                    doc: "Type passing through the tap.",
                    kind: octans_core::ParamKind::TypeId,
                },
            ],
        })
    }

    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("in", T::type_spec())]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", T::type_spec())]
    }
    fn process(&self, ctx: &Context, _l: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        let v = inputs.get::<T>("in");
        ctx.log(self.level, self.label.clone(), format!("{v:?}"));
        outputs.set("out", v.clone());
    }
}

/// Renders a type-erased value of type `T` via its `Debug` impl (for [`LogFmt`] args).
fn render_dbg<T: Any + Debug>(v: &Value) -> String {
    v.downcast_ref::<T>()
        .map(|x| format!("{x:?}"))
        .unwrap_or_default()
}

type Render = fn(&Value) -> String;

/// A logger driven by a **format string** with `{{name}}` placeholders. Each placeholder is
/// filled by the value on the like-named typed input port. Declare ports (and their types) with
/// [`arg`](LogFmt::arg):
///
/// ```ignore
/// let l = LogFmt::warning("vision", "found {{n}} blobs near {{p}}")
///     .arg::<u32>("n")
///     .arg::<Pt3>("p");
/// ```
///
/// Each tick it renders every arg (via `Debug`), substitutes them into the template, and emits a
/// [`Diagnostic`](octans_core::Diagnostic) at the chosen severity. Args are required inputs, so if
/// any is absent the node skips that tick (it never logs a half-filled template).
pub struct LogFmt {
    level: LogLevel,
    source: String,
    template: String,
    args: Vec<(&'static str, TypeSpec, Render)>,
}

impl LogFmt {
    pub fn new(level: LogLevel, source: impl Into<String>, template: impl Into<String>) -> Self {
        Self {
            level,
            source: source.into(),
            template: template.into(),
            args: Vec::new(),
        }
    }
    pub fn error(source: impl Into<String>, template: impl Into<String>) -> Self {
        Self::new(LogLevel::Error, source, template)
    }
    pub fn warning(source: impl Into<String>, template: impl Into<String>) -> Self {
        Self::new(LogLevel::Warning, source, template)
    }
    pub fn info(source: impl Into<String>, template: impl Into<String>) -> Self {
        Self::new(LogLevel::Info, source, template)
    }

    /// Declare a typed input port named `name`; its value fills `{{name}}` in the template.
    pub fn arg<T: RegisteredType + Debug>(mut self, name: &str) -> Self {
        self.args
            .push((leak(name), T::type_spec(), render_dbg::<T>));
        self
    }

    /// Declare an arg by runtime element id (deserialization). Non-primitive values still fill
    /// their port and gate the log, but render as `<value>`.
    pub fn arg_dyn(mut self, name: &str, elem: &str) -> Self {
        self.args.push((
            leak(name),
            TypeSpec::scalar(leak(elem)),
            render_for(elem).unwrap_or(render_opaque),
        ));
        self
    }

    /// Rebuild from the JSON emitted by this node's `to_json` (the serde factory).
    pub fn from_json(cfg: &serde_json::Value) -> LogFmt {
        let str_of = |k: &str, d: &'static str| -> String {
            cfg.get(k).and_then(|v| v.as_str()).unwrap_or(d).to_string()
        };
        let mut lf = LogFmt::new(
            level_of(&str_of("level", "info")),
            str_of("source", "log"),
            str_of("template", ""),
        );
        if let Some(args) = cfg.get("args").and_then(|v| v.as_array()) {
            for a in args {
                if let (Some(name), Some(elem)) = (
                    a.get("name").and_then(|v| v.as_str()),
                    a.get("elem").and_then(|v| v.as_str()),
                ) {
                    lf = lf.arg_dyn(name, elem);
                }
            }
        }
        lf
    }
}

impl Node for LogFmt {
    fn node_type(&self) -> &'static str {
        "octans.diag.log_fmt"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "level": level_str(self.level),
            "source": self.source,
            "template": self.template,
            "args": self
                .args
                .iter()
                .map(|(n, ty, _)| serde_json::json!({ "name": n, "elem": ty.id }))
                .collect::<Vec<_>>(),
        })
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(octans_core::ParamSchema {
            fields: vec![
                octans_core::ParamField {
                    name: "level",
                    doc: "Severity of the emitted diagnostics.",
                    kind: octans_core::ParamKind::Enum {
                        options: vec!["error", "warning", "info"],
                    },
                },
                octans_core::ParamField {
                    name: "source",
                    doc: "Label the log lines are tagged with.",
                    kind: octans_core::ParamKind::Text,
                },
                octans_core::ParamField {
                    name: "template",
                    doc: "Message template; {{{{name}}}} is filled by the like-named input.",
                    kind: octans_core::ParamKind::Text,
                },
                octans_core::ParamField {
                    name: "args",
                    doc: "Typed input ports; each fills its {{name}} placeholder.",
                    kind: octans_core::ParamKind::List {
                        item: Box::new(octans_core::ParamKind::Struct {
                            fields: vec![
                                octans_core::ParamField {
                                    name: "name",
                                    doc: "Port + placeholder name.",
                                    kind: octans_core::ParamKind::Text,
                                },
                                octans_core::ParamField {
                                    name: "elem",
                                    doc: "Port type.",
                                    kind: octans_core::ParamKind::TypeId,
                                },
                            ],
                        }),
                    },
                },
            ],
        })
    }

    fn inputs(&self) -> Vec<PortSpec> {
        self.args
            .iter()
            .map(|(name, ty, _)| PortSpec::new(name, ty.clone()))
            .collect()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn process(&self, ctx: &Context, _l: &mut dyn Any, inputs: &Inputs, _o: &mut Outputs) {
        let mut msg = self.template.clone();
        for (name, _ty, render) in &self.args {
            if let Some(v) = inputs.get_value(name) {
                let pat = ["{{", name, "}}"].concat();
                msg = msg.replace(&pat, &render(v));
            }
        }
        ctx.log(self.level, self.source.clone(), msg);
    }
}
