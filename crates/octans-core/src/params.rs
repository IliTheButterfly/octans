//! Parameter schemas — how a node describes its editable properties to a UI.
//!
//! A [`ParamSchema`] lists a node's config fields with enough metadata (kind, range, doc) for a
//! property panel to render real widgets — a slider for a ranged number, a checkbox for a bool,
//! an add/remove row list for a `Vec` — instead of a raw JSON editor. Authors don't write
//! schemas by hand for serde nodes: `#[derive(NodeParams)]` (octans-macros) derives one from the
//! struct's fields, field types, doc comments, and `#[param(min = …, max = …)]` /
//! `#[param(options = "a,b")]` / `#[param(type_id)]` / `#[param(custom = "…")]` attributes, and
//! `#[node(params)]` wires it into [`Node::param_schema`](crate::Node::param_schema).
//! Hand-written nodes implement [`Node::param_schema`](crate::Node::param_schema) directly.
//!
//! The Unity analogy: the derived schema is the *default inspector*; [`ParamKind::Custom`] is a
//! *PropertyDrawer* hook — the author tags a field with a renderer id, and a UI that registered a
//! renderer under that id draws it (unregistered ids fall back to the JSON editor). UIs can also
//! register a whole-node editor (a *CustomEditor*) keyed by node type id.

/// A node's editable parameters, in field-declaration order.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamSchema {
    pub fields: Vec<ParamField>,
}

/// One editable field.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamField {
    pub name: &'static str,
    /// The field's doc comment (shown as a tooltip). Empty if undocumented.
    pub doc: &'static str,
    pub kind: ParamKind,
}

/// What widget a field wants. Ranges are `f64` regardless of the field's integer width; the
/// JSON value's own int/float flavor drives (de)serialization.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamKind {
    Bool,
    /// Any integer field (signed or unsigned — the JSON value knows which).
    Int {
        min: Option<f64>,
        max: Option<f64>,
    },
    Float {
        min: Option<f64>,
        max: Option<f64>,
    },
    Text,
    /// A fixed-size float array (positions, velocities): `[f64; N]` / `[f32; N]`.
    FloatArray {
        len: usize,
    },
    /// A fixed-size integer array (`[u32; N]`, numeric tuples like `(i32, i32, i32)`).
    IntArray {
        len: usize,
    },
    /// A `String` field restricted to one of `options` — rendered as a dropdown. Declared with
    /// `#[param(options = "add,subtract,…")]`; this is how a Blender-style op selector works.
    Enum {
        options: Vec<&'static str>,
    },
    /// A `String` field holding a registered engine type id (`"octans.f64"`, …) — rendered as a
    /// type picker over the live registry. Declared with `#[param(type_id)]`.
    TypeId,
    /// A variable-length list (a `Vec` field): rendered as rows with add/remove/reorder. `item`
    /// describes one element; ➕ appends [`ParamKind::default_json`] of the item.
    List {
        item: Box<ParamKind>,
    },
    /// A nested object with its own named fields (e.g. one element of a list of structs).
    Struct {
        fields: Vec<ParamField>,
    },
    /// An author-registered custom renderer (the Unity *PropertyDrawer* hook), declared with
    /// `#[param(custom = "my.renderer.id")]`. UIs render the field with the renderer they
    /// registered under `id`, falling back to the JSON editor when none is registered.
    Custom {
        id: &'static str,
    },
    /// Anything else — rendered by a generic JSON editor.
    Json,
}

impl ParamKind {
    /// A sensible starting JSON value for this kind — what a UI's ➕ inserts into a `List`, and
    /// what nested editors use for missing fields.
    pub fn default_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            ParamKind::Bool => json!(false),
            ParamKind::Int { min, .. } => json!(min.unwrap_or(0.0).max(0.0) as i64),
            ParamKind::Float { min, .. } => json!(min.unwrap_or(0.0)),
            ParamKind::Text => json!(""),
            ParamKind::FloatArray { len } => json!(vec![0.0; *len]),
            ParamKind::IntArray { len } => json!(vec![0; *len]),
            ParamKind::Enum { options } => json!(options.first().copied().unwrap_or("")),
            ParamKind::TypeId => json!("octans.f64"),
            ParamKind::List { .. } => json!([]),
            ParamKind::Struct { fields } => {
                let mut obj = serde_json::Map::new();
                for f in fields {
                    obj.insert(f.name.to_string(), f.kind.default_json());
                }
                serde_json::Value::Object(obj)
            }
            ParamKind::Custom { .. } | ParamKind::Json => serde_json::Value::Null,
        }
    }
}
