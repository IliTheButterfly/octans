//! Property editors for a node's JSON config (`Node::to_json`).
//!
//! Three tiers, Unity-style:
//! - A **node editor** registered for a node type id ([`PropertyRenderers::register_node_editor`],
//!   the `CustomEditor` analogue) replaces the whole default panel for that node.
//! - Otherwise [`schema_editor`] renders the *default inspector*: one kind-appropriate widget per
//!   [`ParamSchema`] field (sliders, checkboxes, dropdowns, type pickers, add/remove lists…).
//!   A field declared `ParamKind::Custom { id }` is drawn by the field renderer registered under
//!   that id ([`PropertyRenderers::register_field`], the `PropertyDrawer` analogue).
//! - [`json_editor`] is the generic recursive fallback for nodes without a schema — still fully
//!   editable, including array add/remove.
//!
//! All editors mutate the JSON in place and return whether anything changed this frame; the
//! caller rebuilds the node from the edited JSON via a serde factory.

use eframe::egui::{self, DragValue};
use octans_core::{ParamField, ParamKind, ParamSchema};
use serde_json::Value;
use std::collections::HashMap;

/// `(type id, display name)` pairs for the type pickers, sorted by id.
pub type TypeList = [(String, String)];

/// A custom renderer: draws widgets for a JSON value, returns whether it changed it.
pub type Renderer = Box<dyn Fn(&mut egui::Ui, &mut Value, &TypeList) -> bool + Send + Sync>;

/// Author-registered property renderers (Unity's `PropertyDrawer` / `CustomEditor`).
#[derive(Default)]
pub struct PropertyRenderers {
    fields: HashMap<String, Renderer>,
    nodes: HashMap<String, Renderer>,
}

impl PropertyRenderers {
    /// Register a **field** renderer under an id; fields declared
    /// `#[param(custom = "that.id")]` are drawn with it.
    pub fn register_field(
        &mut self,
        id: impl Into<String>,
        f: impl Fn(&mut egui::Ui, &mut Value, &TypeList) -> bool + Send + Sync + 'static,
    ) {
        self.fields.insert(id.into(), Box::new(f));
    }

    /// Register a whole-node editor keyed by node type id; it replaces the default panel for
    /// that node type (it receives the node's full config JSON).
    pub fn register_node_editor(
        &mut self,
        type_id: impl Into<String>,
        f: impl Fn(&mut egui::Ui, &mut Value, &TypeList) -> bool + Send + Sync + 'static,
    ) {
        self.nodes.insert(type_id.into(), Box::new(f));
    }

    pub(crate) fn node_editor(&self, type_id: &str) -> Option<&Renderer> {
        self.nodes.get(type_id)
    }

    pub(crate) fn field(&self, id: &str) -> Option<&Renderer> {
        self.fields.get(id)
    }
}

/// Everything the default editors need besides the value: the type list for `TypeId` pickers and
/// the author-registered custom renderers.
pub(crate) struct RenderCtx<'a> {
    pub types: &'a TypeList,
    pub renderers: &'a PropertyRenderers,
}

/// Schema-driven property panel: one labeled, doc-tooltipped, kind-appropriate widget per field.
/// Missing config keys are materialized with the kind's default so every declared field is
/// editable.
pub(crate) fn schema_editor(
    ui: &mut egui::Ui,
    schema: &ParamSchema,
    value: &mut Value,
    ctx: &RenderCtx,
) -> bool {
    if !value.is_object() {
        *value = Value::Object(serde_json::Map::new());
    }
    let Some(obj) = value.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for f in &schema.fields {
        if !obj.contains_key(f.name) {
            obj.insert(f.name.to_string(), f.kind.default_json());
            changed = true;
        }
    }
    for f in &schema.fields {
        let Some(v) = obj.get_mut(f.name) else {
            continue;
        };
        if wide_kind(&f.kind) {
            let label = ui.label(egui::RichText::new(f.name).small().strong());
            if !f.doc.is_empty() {
                label.on_hover_text(f.doc);
            }
            changed |= field_widget(ui, f.name, &f.kind, v, ctx);
        } else {
            ui.horizontal(|ui| {
                let label = ui.label(f.name);
                if !f.doc.is_empty() {
                    label.on_hover_text(f.doc);
                }
                changed |= field_widget(ui, f.name, &f.kind, v, ctx);
            });
        }
    }
    changed
}

/// Prettify an enum option id for display: `less_than` → `Less Than`, `atan2` → `Atan2`.
pub(crate) fn pretty_op(op: &str) -> String {
    op.split('_')
        .map(|w| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Blender's Math/Vector-Math operation groups. `None` for ops we don't categorize.
fn op_category(op: &str) -> Option<&'static str> {
    Some(match op {
        "add" | "subtract" | "multiply" | "divide" | "multiply_add" | "power" | "log" | "sqrt"
        | "exp" | "abs" | "cross" | "scale" | "normalize" | "negate" => "Functions",
        "min" | "max" | "less_than" | "greater_than" | "sign" | "compare" => "Comparison",
        "round" | "floor" | "ceil" | "trunc" | "fract" | "modulo" | "wrap" | "snap"
        | "ping_pong" => "Rounding",
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2" | "sinh" | "cosh" | "tanh" => {
            "Trigonometric"
        }
        "radians" | "degrees" => "Conversion",
        "lerp" => "Interpolation",
        _ => return None,
    })
}

/// Group enum options into Blender-style categories (in display order), or `None` when the option
/// set isn't a known math family (few options, or any option we don't categorize) — those render
/// as a plain single-column list.
pub(crate) fn categorized(options: &[&str]) -> Option<Vec<(&'static str, Vec<String>)>> {
    const ORDER: &[&str] = &[
        "Functions",
        "Comparison",
        "Rounding",
        "Trigonometric",
        "Conversion",
        "Interpolation",
    ];
    if options.len() < 8 || options.iter().any(|o| op_category(o).is_none()) {
        return None;
    }
    let mut groups: Vec<(&'static str, Vec<String>)> =
        ORDER.iter().map(|c| (*c, Vec::new())).collect();
    for o in options {
        if let Some(cat) = op_category(o) {
            if let Some(g) = groups.iter_mut().find(|(n, _)| *n == cat) {
                g.1.push((*o).to_string());
            }
        }
    }
    groups.retain(|(_, v)| !v.is_empty());
    Some(groups)
}

/// A dropdown over string `options`, showing the current value and returning the newly-picked one
/// (or `None`). Known math families render Blender-style as multiple category columns; everything
/// else is a plain list. Shared by the properties panel and the on-node operation dropdown.
pub(crate) fn enum_dropdown(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    current: &str,
    options: &[&'static str],
    width: f32,
) -> Option<String> {
    let mut chosen = None;
    let mut combo = egui::ComboBox::from_id_salt(id_salt).selected_text(pretty_op(current));
    if width > 0.0 {
        combo = combo.width(width);
    }
    combo.show_ui(ui, |ui| {
        match categorized(options) {
            Some(groups) => {
                ui.horizontal_top(|ui| {
                    for (cat, ops) in &groups {
                        ui.vertical(|ui| {
                            ui.strong(*cat);
                            for o in ops {
                                if ui.selectable_label(current == o, pretty_op(o)).clicked()
                                    && current != o
                                {
                                    chosen = Some(o.clone());
                                }
                            }
                        });
                        ui.add_space(6.0);
                    }
                });
            }
            None => {
                for o in options {
                    if ui.selectable_label(current == *o, pretty_op(o)).clicked() && current != *o {
                        chosen = Some((*o).to_string());
                    }
                }
            }
        }
    });
    chosen
}

/// Kinds that want the full panel width (label above) instead of an inline label+widget row.
fn wide_kind(kind: &ParamKind) -> bool {
    matches!(
        kind,
        ParamKind::List { .. } | ParamKind::Struct { .. } | ParamKind::Json
    )
}

fn field_widget(
    ui: &mut egui::Ui,
    name: &str,
    kind: &ParamKind,
    v: &mut Value,
    ctx: &RenderCtx,
) -> bool {
    match kind {
        ParamKind::Enum { options } => {
            let cur = v.as_str().unwrap_or("").to_string();
            if let Some(picked) = enum_dropdown(ui, ("param-enum", ui.id(), name), &cur, options, 0.0)
            {
                *v = Value::String(picked);
                true
            } else {
                false
            }
        }
        ParamKind::TypeId => {
            let cur = v.as_str().unwrap_or("").to_string();
            let short = cur.rsplit('.').next().unwrap_or("?").to_string();
            let mut changed = false;
            egui::ComboBox::from_id_salt(("param-type", ui.id(), name))
                .selected_text(short)
                .show_ui(ui, |ui| {
                    for (id, disp) in ctx.types {
                        if ui.selectable_label(cur == *id, disp.as_str()).clicked() && cur != *id {
                            *v = Value::String(id.clone());
                            changed = true;
                        }
                    }
                });
            changed
        }
        ParamKind::Bool => {
            let mut b = v.as_bool().unwrap_or(false);
            let r = ui.checkbox(&mut b, "");
            if r.changed() {
                *v = Value::Bool(b);
            }
            r.changed()
        }
        ParamKind::Int { min, max } => int_widget(ui, v, *min, *max),
        ParamKind::Float { min, max } => float_widget(ui, v, *min, *max),
        ParamKind::Text => {
            let mut s = v.as_str().unwrap_or("").to_string();
            let r = ui.text_edit_singleline(&mut s);
            if r.changed() {
                *v = Value::String(s);
            }
            r.changed()
        }
        ParamKind::FloatArray { .. } => {
            let Some(arr) = v.as_array_mut() else {
                return json_editor(ui, v);
            };
            let mut changed = false;
            ui.horizontal(|ui| {
                for elem in arr.iter_mut() {
                    let mut x = elem.as_f64().unwrap_or(0.0);
                    if ui.add(DragValue::new(&mut x).speed(0.05)).changed() {
                        if let Some(n) = serde_json::Number::from_f64(x) {
                            *elem = Value::Number(n);
                            changed = true;
                        }
                    }
                }
            });
            changed
        }
        ParamKind::IntArray { .. } => {
            let Some(arr) = v.as_array_mut() else {
                return json_editor(ui, v);
            };
            let mut changed = false;
            ui.horizontal(|ui| {
                for elem in arr.iter_mut() {
                    changed |= edit_number(ui, elem);
                }
            });
            changed
        }
        ParamKind::List { item } => {
            let Some(arr) = v.as_array_mut() else {
                *v = Value::Array(Vec::new());
                return true;
            };
            let mut changed = false;
            let mut remove: Option<usize> = None;
            let mut swap: Option<(usize, usize)> = None;
            let n = arr.len();
            for (i, elem) in arr.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.push_id(("list-item", name, i), |ui| {
                        if ui.small_button("✕").on_hover_text("remove").clicked() {
                            remove = Some(i);
                        }
                        if i > 0 && ui.small_button("⬆").clicked() {
                            swap = Some((i - 1, i));
                        }
                        if i + 1 < n && ui.small_button("⬇").clicked() {
                            swap = Some((i, i + 1));
                        }
                        changed |= field_widget(ui, name, item, elem, ctx);
                    });
                });
            }
            if let Some(i) = remove {
                arr.remove(i);
                changed = true;
            }
            if let Some((a, b)) = swap {
                arr.swap(a, b);
                changed = true;
            }
            if ui.small_button("➕ add").clicked() {
                arr.push(item.default_json());
                changed = true;
            }
            changed
        }
        ParamKind::Struct { fields } => {
            if !v.is_object() {
                *v = Value::Object(serde_json::Map::new());
            }
            let Some(obj) = v.as_object_mut() else {
                return false;
            };
            let mut changed = false;
            for f in fields {
                if !obj.contains_key(f.name) {
                    obj.insert(f.name.to_string(), f.kind.default_json());
                    changed = true;
                }
            }
            for f in fields {
                let Some(fv) = obj.get_mut(f.name) else {
                    continue;
                };
                let label = ui.label(f.name);
                if !f.doc.is_empty() {
                    label.on_hover_text(f.doc);
                }
                changed |= field_widget(ui, f.name, &f.kind, fv, ctx);
            }
            changed
        }
        ParamKind::Custom { id } => match ctx.renderers.field(id) {
            Some(r) => r(ui, v, ctx.types),
            None => json_editor(ui, v),
        },
        ParamKind::Json => json_editor(ui, v),
    }
}

/// A struct field list usable as a standalone schema (for tests / composite sections).
#[allow(dead_code)]
pub(crate) fn schema_of(fields: Vec<ParamField>) -> ParamSchema {
    ParamSchema { fields }
}

/// Integer widget preserving the JSON value's u64/i64 flavor; a slider when fully bounded.
fn int_widget(ui: &mut egui::Ui, v: &mut Value, min: Option<f64>, max: Option<f64>) -> bool {
    if v.is_u64() {
        let mut x = v.as_u64().unwrap_or(0);
        let changed = match (min, max) {
            (Some(lo), Some(hi)) => ui
                .add(egui::Slider::new(&mut x, lo.max(0.0) as u64..=hi as u64))
                .changed(),
            _ => ui
                .add(DragValue::new(&mut x).range(min.unwrap_or(0.0)..=max.unwrap_or(f64::MAX)))
                .changed(),
        };
        if changed {
            *v = Value::from(x);
        }
        changed
    } else {
        let mut x = v.as_i64().unwrap_or(0);
        let changed = match (min, max) {
            (Some(lo), Some(hi)) => ui
                .add(egui::Slider::new(&mut x, lo as i64..=hi as i64))
                .changed(),
            _ => ui
                .add(
                    DragValue::new(&mut x).range(min.unwrap_or(f64::MIN)..=max.unwrap_or(f64::MAX)),
                )
                .changed(),
        };
        if changed {
            *v = Value::from(x);
        }
        changed
    }
}

fn float_widget(ui: &mut egui::Ui, v: &mut Value, min: Option<f64>, max: Option<f64>) -> bool {
    let mut x = v.as_f64().unwrap_or(0.0);
    let changed = match (min, max) {
        (Some(lo), Some(hi)) => ui.add(egui::Slider::new(&mut x, lo..=hi)).changed(),
        _ => ui
            .add(
                DragValue::new(&mut x)
                    .speed(0.5)
                    .range(min.unwrap_or(f64::MIN)..=max.unwrap_or(f64::MAX)),
            )
            .changed(),
    };
    if changed {
        if let Some(n) = serde_json::Number::from_f64(x) {
            *v = Value::Number(n);
        }
    }
    changed
}

/// Edit a JSON value in place. Arrays get add/remove rows so even schema-less configs stay fully
/// editable. Returns `true` if the user changed it this frame.
pub(crate) fn json_editor(ui: &mut egui::Ui, value: &mut Value) -> bool {
    match value {
        Value::Object(map) => {
            let mut changed = false;
            for (k, v) in map.iter_mut() {
                if matches!(v, Value::Object(_) | Value::Array(_)) {
                    ui.label(egui::RichText::new(k.as_str()).small().strong());
                    ui.indent(("json-obj", k.as_str()), |ui| {
                        changed |= json_editor(ui, v);
                    });
                } else {
                    let inner = ui.horizontal(|ui| {
                        ui.label(k.as_str());
                        json_editor(ui, v)
                    });
                    changed |= inner.inner;
                }
            }
            changed
        }
        Value::Array(arr) => {
            let mut changed = false;
            let mut remove: Option<usize> = None;
            for (i, v) in arr.iter_mut().enumerate() {
                let inner = ui.horizontal(|ui| {
                    ui.push_id(("json-arr", i), |ui| {
                        if ui.small_button("✕").on_hover_text("remove").clicked() {
                            remove = Some(i);
                        }
                        json_editor(ui, v)
                    })
                    .inner
                });
                changed |= inner.inner;
            }
            if let Some(i) = remove {
                arr.remove(i);
                changed = true;
            }
            if ui.small_button("➕ add").clicked() {
                // Clone the last element's shape so lists of structs grow structurally.
                let proto = arr.last().cloned().unwrap_or(Value::from(0.0));
                arr.push(proto);
                changed = true;
            }
            changed
        }
        Value::Bool(b) => ui.checkbox(b, "").changed(),
        Value::String(s) => ui.text_edit_singleline(s).changed(),
        Value::Number(_) => edit_number(ui, value),
        Value::Null => {
            ui.weak("null");
            false
        }
    }
}

/// Edit a JSON number, preserving its integer/float flavor (so it still deserializes correctly).
fn edit_number(ui: &mut egui::Ui, value: &mut Value) -> bool {
    if value.is_u64() {
        let mut x = value.as_u64().unwrap_or(0);
        let r = ui.add(DragValue::new(&mut x));
        if r.changed() {
            *value = Value::from(x);
        }
        r.changed()
    } else if value.is_i64() {
        let mut x = value.as_i64().unwrap_or(0);
        let r = ui.add(DragValue::new(&mut x));
        if r.changed() {
            *value = Value::from(x);
        }
        r.changed()
    } else {
        let mut x = value.as_f64().unwrap_or(0.0);
        let r = ui.add(DragValue::new(&mut x).speed(0.5));
        if r.changed() {
            if let Some(n) = serde_json::Number::from_f64(x) {
                *value = Value::Number(n);
            }
        }
        r.changed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use octans_core::ParamKind;

    #[test]
    fn pretty_op_titlecases() {
        assert_eq!(pretty_op("less_than"), "Less Than");
        assert_eq!(pretty_op("multiply_add"), "Multiply Add");
        assert_eq!(pretty_op("sin"), "Sin");
    }

    #[test]
    fn math_ops_group_into_blender_categories() {
        // The full Math op set → categorized into columns (order preserved).
        let math = [
            "add", "subtract", "multiply", "divide", "min", "max", "sin", "cos", "round", "floor",
            "radians", "degrees", "compare",
        ];
        let groups = categorized(&math).expect("math is categorized");
        let names: Vec<&str> = groups.iter().map(|(c, _)| *c).collect();
        assert_eq!(
            names,
            vec!["Functions", "Comparison", "Rounding", "Trigonometric", "Conversion"]
        );
        // A small / unknown enum (e.g. a diag level) stays a flat list.
        assert!(categorized(&["debug", "info", "warn"]).is_none());
    }

    #[test]
    fn number_flavors_are_preserved_by_from() {
        // These are the conversions edit_number relies on; they must keep int/float typing.
        assert!(Value::from(64u64).is_u64());
        assert!(Value::from(-3i64).is_i64());
        assert!(Value::Number(serde_json::Number::from_f64(400.0).unwrap()).is_f64());
    }

    #[test]
    fn default_json_matches_kinds() {
        assert_eq!(ParamKind::Bool.default_json(), serde_json::json!(false));
        assert_eq!(
            ParamKind::IntArray { len: 3 }.default_json(),
            serde_json::json!([0, 0, 0])
        );
        let st = ParamKind::Struct {
            fields: vec![
                octans_core::ParamField {
                    name: "name",
                    doc: "",
                    kind: ParamKind::Text,
                },
                octans_core::ParamField {
                    name: "elem",
                    doc: "",
                    kind: ParamKind::TypeId,
                },
            ],
        };
        assert_eq!(
            st.default_json(),
            serde_json::json!({ "name": "", "elem": "octans.f64" })
        );
        let list = ParamKind::List { item: Box::new(st) };
        assert_eq!(list.default_json(), serde_json::json!([]));
    }

    #[test]
    fn property_renderers_register_and_resolve() {
        let mut r = PropertyRenderers::default();
        r.register_field("my.drawer", |_ui, _v, _t| false);
        r.register_node_editor("octans.custom.node", |_ui, _v, _t| true);
        assert!(r.field("my.drawer").is_some());
        assert!(r.field("other").is_none());
        assert!(r.node_editor("octans.custom.node").is_some());
    }
}
