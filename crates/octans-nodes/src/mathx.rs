//! Math / logic / utility nodes, modeled on Blender's shader & compositor node set: a single
//! `Math` node with an operation dropdown (not thirty node types), boolean logic, comparisons,
//! value sources, clamp/map-range/mix, deterministic white noise, and type conversions.
//!
//! Data inputs are **parameter ports** (wireable, with defaults when unconnected); the operation
//! selectors are **config enums** rendered as dropdowns by the property panel
//! (`#[param(options = "…")]`).

use octans_core::{
    Catalog, Context, Inputs, Node, NodeRegistry, Outputs, PortSpec, RegisteredType, Value,
};
use octans_macros::{node, NodeParams};
use serde::{Deserialize, Serialize};
use std::any::Any;

// ---------------------------------------------------------------------------
// Math (f64)
// ---------------------------------------------------------------------------

/// Scalar math on `a`, `b` (and `c` for `compare`/`multiply_add`/`wrap`), like Blender's Math
/// node. Unknown ops yield `0.0`.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct Math {
    /// The operation.
    #[param(
        options = "add,subtract,multiply,divide,power,log,sqrt,abs,exp,min,max,less_than,greater_than,sign,compare,round,floor,ceil,trunc,fract,modulo,wrap,snap,ping_pong,sin,cos,tan,asin,acos,atan,atan2,sinh,cosh,tanh,radians,degrees,multiply_add"
    )]
    pub op: String,
}

impl Math {
    /// How many operands `op` consumes — the node exposes exactly these sockets
    /// (Blender's Math node does the same; `floor` shows one field, `add` two).
    pub fn arity(op: &str) -> usize {
        match op {
            "sqrt" | "abs" | "exp" | "sign" | "round" | "floor" | "ceil" | "trunc" | "fract"
            | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "sinh" | "cosh" | "tanh"
            | "radians" | "degrees" => 1,
            "compare" | "wrap" | "multiply_add" => 3,
            _ => 2,
        }
    }

    fn eval(&self, a: f64, b: f64, c: f64) -> f64 {
        match self.op.as_str() {
            "add" => a + b,
            "subtract" => a - b,
            "multiply" => a * b,
            "divide" => {
                if b != 0.0 {
                    a / b
                } else {
                    0.0
                }
            }
            "power" => a.powf(b),
            "log" => {
                if b > 0.0 && b != 1.0 {
                    a.log(b)
                } else {
                    a.ln()
                }
            }
            "sqrt" => a.max(0.0).sqrt(),
            "abs" => a.abs(),
            "exp" => a.exp(),
            "min" => a.min(b),
            "max" => a.max(b),
            "less_than" => (a < b) as u8 as f64,
            "greater_than" => (a > b) as u8 as f64,
            "sign" => {
                if a > 0.0 {
                    1.0
                } else if a < 0.0 {
                    -1.0
                } else {
                    0.0
                }
            }
            "compare" => ((a - b).abs() <= c) as u8 as f64,
            "round" => a.round(),
            "floor" => a.floor(),
            "ceil" => a.ceil(),
            "trunc" => a.trunc(),
            "fract" => a - a.floor(),
            "modulo" => {
                if b != 0.0 {
                    a % b
                } else {
                    0.0
                }
            }
            // Wrap `a` into [c, b) (Blender's wrap(value, max, min)).
            "wrap" => {
                let range = b - c;
                if range != 0.0 {
                    a - range * ((a - c) / range).floor()
                } else {
                    0.0
                }
            }
            "snap" => {
                if b != 0.0 {
                    (a / b).floor() * b
                } else {
                    0.0
                }
            }
            "ping_pong" => {
                if b != 0.0 {
                    b - ((a.rem_euclid(2.0 * b)) - b).abs()
                } else {
                    0.0
                }
            }
            "sin" => a.sin(),
            "cos" => a.cos(),
            "tan" => a.tan(),
            "asin" => a.asin(),
            "acos" => a.acos(),
            "atan" => a.atan(),
            "atan2" => a.atan2(b),
            "sinh" => a.sinh(),
            "cosh" => a.cosh(),
            "tanh" => a.tanh(),
            "radians" => a.to_radians(),
            "degrees" => a.to_degrees(),
            "multiply_add" => a * b + c,
            _ => 0.0,
        }
    }
}

impl Node for Math {
    fn node_type(&self) -> &'static str {
        "octans.math.math"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(Self::node_params())
    }
    fn inputs(&self) -> Vec<PortSpec> {
        ["a", "b", "c"][..Self::arity(&self.op)]
            .iter()
            .map(|n| PortSpec::with_default(n, f64::type_spec(), Value::new(0.0f64)))
            .collect()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("value", f64::type_spec())]
    }
    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        inputs: &Inputs,
        outputs: &mut Outputs,
    ) {
        let get = |p: &str| -> f64 {
            inputs
                .get_value(p)
                .and_then(|v| v.downcast_ref::<f64>())
                .copied()
                .unwrap_or(0.0)
        };
        outputs.set("value", self.eval(get("a"), get("b"), get("c")));
    }
}

// ---------------------------------------------------------------------------
// Reroute (typed passthrough)
// ---------------------------------------------------------------------------

/// A typed passthrough: `out = in`, like Blender's reroute dot. It's also the seed body of a
/// freshly created loop/switch/group zone — a valid 1-in/1-out boundary you replace with real
/// nodes.
pub struct Reroute {
    pub elem: octans_core::TypeSpec,
}

impl Reroute {
    pub fn new_dyn(elem: octans_core::TypeSpec) -> Self {
        Self { elem }
    }
}

impl Node for Reroute {
    fn node_type(&self) -> &'static str {
        "octans.core.reroute"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "elem": self.elem.id })
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(octans_core::ParamSchema {
            fields: vec![octans_core::ParamField {
                name: "elem",
                doc: "Type passing through.",
                kind: octans_core::ParamKind::TypeId,
            }],
        })
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("in", self.elem.clone())]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("out", self.elem.clone())]
    }
    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        inputs: &Inputs,
        outputs: &mut Outputs,
    ) {
        outputs.set_value("out", inputs.value("in").clone());
    }
}

// ---------------------------------------------------------------------------
// Boolean logic & comparison
// ---------------------------------------------------------------------------

/// Boolean logic on `a`, `b` (`not` uses only `a`), like Blender's Boolean Math.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct BoolMath {
    /// The operation.
    #[param(options = "and,or,xor,nand,nor,xnor,not")]
    pub op: String,
}

impl BoolMath {
    /// How many operands `op` consumes (`not` shows a single socket, like Blender).
    pub fn arity(op: &str) -> usize {
        if op == "not" {
            1
        } else {
            2
        }
    }

    fn eval(&self, a: bool, b: bool) -> bool {
        match self.op.as_str() {
            "and" => a && b,
            "or" => a || b,
            "xor" => a != b,
            "nand" => !(a && b),
            "nor" => !(a || b),
            "xnor" => a == b,
            "not" => !a,
            _ => false,
        }
    }
}

impl Node for BoolMath {
    fn node_type(&self) -> &'static str {
        "octans.logic.boolean"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
    fn param_schema(&self) -> Option<octans_core::ParamSchema> {
        Some(Self::node_params())
    }
    fn inputs(&self) -> Vec<PortSpec> {
        ["a", "b"][..Self::arity(&self.op)]
            .iter()
            .map(|n| PortSpec::with_default(n, bool::type_spec(), Value::new(false)))
            .collect()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("value", bool::type_spec())]
    }
    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        inputs: &Inputs,
        outputs: &mut Outputs,
    ) {
        let get = |p: &str| -> bool {
            inputs
                .get_value(p)
                .and_then(|v| v.downcast_ref::<bool>())
                .copied()
                .unwrap_or(false)
        };
        outputs.set("value", self.eval(get("a"), get("b")));
    }
}

/// Compare two scalars → bool (`equal`/`not_equal` use `epsilon`).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct Compare {
    /// The comparison.
    #[param(options = "less,less_equal,greater,greater_equal,equal,not_equal")]
    pub op: String,
    /// Tolerance for (in)equality.
    #[param(min = 0.0, max = 1000000.0)]
    pub epsilon: f64,
}

#[node(id = "octans.logic.compare", out = "value", serde, params)]
impl Compare {
    fn process(
        &self,
        #[param(default = 0.0f64)] a: &f64,
        #[param(default = 0.0f64)] b: &f64,
    ) -> bool {
        let (a, b) = (*a, *b);
        match self.op.as_str() {
            "less" => a < b,
            "less_equal" => a <= b,
            "greater" => a > b,
            "greater_equal" => a >= b,
            "equal" => (a - b).abs() <= self.epsilon,
            "not_equal" => (a - b).abs() > self.epsilon,
            _ => false,
        }
    }
}

// ---------------------------------------------------------------------------
// Value sources
// ---------------------------------------------------------------------------

/// A constant scalar (Blender's Value node).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct FloatValue {
    /// The emitted value.
    pub value: f64,
}

#[node(id = "octans.math.value", out = "value", serde, params)]
impl FloatValue {
    fn process(&self) -> f64 {
        self.value
    }
}

/// A constant integer.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct IntValue {
    /// The emitted value.
    pub value: i64,
}

#[node(id = "octans.math.integer", out = "value", serde, params)]
impl IntValue {
    fn process(&self) -> i64 {
        self.value
    }
}

/// A constant boolean.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct BoolValue {
    /// The emitted value.
    pub value: bool,
}

#[node(id = "octans.logic.bool_value", out = "value", serde, params)]
impl BoolValue {
    fn process(&self) -> bool {
        self.value
    }
}

// Constant sources for the remaining primitive types (f64/i64/bool already have Float/Int/Bool
// Value). Each stores a WIDE field (i64/f64) edited on the node and clamped to the target type on
// output — so the serde factory (which `.expect()`s) can never see an out-of-range config. These
// are hand-written per type: the `#[node(id = …)]` proc-macro can't read its id through a
// `macro_rules` metavariable (it comes out empty), so a stamping macro doesn't work here.

/// A constant `u8` (clamped to 0..=255 on output).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct U8Value {
    /// The emitted value.
    #[param(min = 0, max = 255)]
    pub value: i64,
}
#[node(id = "octans.value.u8", out = "value", serde, params)]
impl U8Value {
    fn process(&self) -> u8 {
        self.value.clamp(0, 255) as u8
    }
}

/// A constant `u16` (clamped to 0..=65535 on output).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct U16Value {
    /// The emitted value.
    #[param(min = 0, max = 65535)]
    pub value: i64,
}
#[node(id = "octans.value.u16", out = "value", serde, params)]
impl U16Value {
    fn process(&self) -> u16 {
        self.value.clamp(0, 65535) as u16
    }
}

/// A constant `u32` (clamped to 0..=4294967295 on output).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct U32Value {
    /// The emitted value.
    #[param(min = 0, max = 4294967295)]
    pub value: i64,
}
#[node(id = "octans.value.u32", out = "value", serde, params)]
impl U32Value {
    fn process(&self) -> u32 {
        self.value.clamp(0, 4294967295) as u32
    }
}

/// A constant `u64` (clamped to a non-negative i64 range on output; on-node editing is i64-wide).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct U64Value {
    /// The emitted value.
    #[param(min = 0, max = 9223372036854775807)]
    pub value: i64,
}
#[node(id = "octans.value.u64", out = "value", serde, params)]
impl U64Value {
    fn process(&self) -> u64 {
        self.value.max(0) as u64
    }
}

/// A constant `i32` (stored wide, clamped to i32 range on output).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct I32Value {
    /// The emitted value.
    pub value: i64,
}
#[node(id = "octans.value.i32", out = "value", serde, params)]
impl I32Value {
    fn process(&self) -> i32 {
        self.value.clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }
}

/// A constant `f32`.
#[derive(Serialize, Deserialize, NodeParams)]
pub struct F32Value {
    /// The emitted value.
    pub value: f64,
}
#[node(id = "octans.value.f32", out = "value", serde, params)]
impl F32Value {
    fn process(&self) -> f32 {
        self.value as f32
    }
}

/// The current tick as a scalar — the scene-time source for animating anything.
#[derive(Serialize, Deserialize)]
pub struct Time;

#[node(id = "octans.math.time", out = "value", serde)]
impl Time {
    fn process(&self, #[ctx] ctx: &Context) -> f64 {
        ctx.tick() as f64
    }
}

/// Deterministic white noise in `[0, 1)`, re-rolled each tick (hash of tick + seed).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct WhiteNoise {
    /// Seed — different seeds give independent streams.
    pub seed: u32,
}

#[node(id = "octans.math.white_noise", out = "value", serde, params)]
impl WhiteNoise {
    fn process(&self, #[ctx] ctx: &Context) -> f64 {
        let mut x = ctx
            .tick()
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(self.seed as u64);
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }
}

// ---------------------------------------------------------------------------
// Range utilities
// ---------------------------------------------------------------------------

/// Clamp `value` into `[min, max]`.
#[derive(Serialize, Deserialize)]
pub struct Clamp;

#[node(id = "octans.math.clamp", out = "value", serde)]
impl Clamp {
    fn process(
        &self,
        #[param(default = 0.0f64)] value: &f64,
        #[param(default = 0.0f64)] min: &f64,
        #[param(default = 1.0f64)] max: &f64,
    ) -> f64 {
        value.clamp(*min, (*max).max(*min))
    }
}

/// Remap `value` from `[from_min, from_max]` to `[to_min, to_max]` (Blender's Map Range).
#[derive(Serialize, Deserialize, NodeParams)]
pub struct MapRange {
    /// Clamp the result to the target range.
    pub clamp: bool,
}

#[node(id = "octans.math.map_range", out = "value", serde, params)]
impl MapRange {
    fn process(
        &self,
        #[param(default = 0.0f64)] value: &f64,
        #[param(default = 0.0f64)] from_min: &f64,
        #[param(default = 1.0f64)] from_max: &f64,
        #[param(default = 0.0f64)] to_min: &f64,
        #[param(default = 1.0f64)] to_max: &f64,
    ) -> f64 {
        let span = from_max - from_min;
        let mut t = if span != 0.0 {
            (value - from_min) / span
        } else {
            0.0
        };
        if self.clamp {
            t = t.clamp(0.0, 1.0);
        }
        to_min + t * (to_max - to_min)
    }
}

/// Linear blend: `a·(1−fac) + b·fac`.
#[derive(Serialize, Deserialize)]
pub struct Mix;

#[node(id = "octans.math.mix", out = "value", serde)]
impl Mix {
    fn process(
        &self,
        #[param(default = 0.5f64)] fac: &f64,
        #[param(default = 0.0f64)] a: &f64,
        #[param(default = 0.0f64)] b: &f64,
    ) -> f64 {
        a * (1.0 - fac) + b * fac
    }
}

// ---------------------------------------------------------------------------
// Conversions (for wiring across port types, e.g. Compare → Switch.select)
// ---------------------------------------------------------------------------

/// `bool` → `u32` (`0`/`1`) — e.g. to drive a `Switch`'s `select`.
#[derive(Serialize, Deserialize)]
pub struct BoolToInt;

#[node(id = "octans.convert.bool_to_int", out = "value", serde)]
impl BoolToInt {
    fn process(&self, #[param(default = false)] value: &bool) -> u32 {
        *value as u32
    }
}

/// `f64` → `u32` (rounded, clamped at 0).
#[derive(Serialize, Deserialize)]
pub struct FloatToInt;

#[node(id = "octans.convert.float_to_int", out = "value", serde)]
impl FloatToInt {
    fn process(&self, #[param(default = 0.0f64)] value: &f64) -> u32 {
        value.round().clamp(0.0, u32::MAX as f64) as u32
    }
}

/// `u32` → `f64`.
#[derive(Serialize, Deserialize)]
pub struct IntToFloat;

#[node(id = "octans.convert.int_to_float", out = "value", serde)]
impl IntToFloat {
    fn process(&self, #[param(default = 0u32)] value: &u32) -> f64 {
        *value as f64
    }
}

/// `u8` → `f64` (raw 0–255).
#[derive(Serialize, Deserialize)]
pub struct ByteToFloat;

#[node(id = "octans.convert.byte_to_float", out = "value", serde)]
impl ByteToFloat {
    fn process(&self, #[param(default = 0u8)] value: &u8) -> f64 {
        *value as f64
    }
}

/// `f64` → `u8` (rounded, clamped to 0–255) — e.g. to drive a `Threshold`'s `thr`.
#[derive(Serialize, Deserialize)]
pub struct FloatToByte;

#[node(id = "octans.convert.float_to_byte", out = "value", serde)]
impl FloatToByte {
    fn process(&self, #[param(default = 0.0f64)] value: &f64) -> u8 {
        value.round().clamp(0.0, 255.0) as u8
    }
}

// ---------------------------------------------------------------------------
// Registration
// ---------------------------------------------------------------------------

pub fn register_math_factories(reg: &mut NodeRegistry) {
    reg.register_serde::<Math>("octans.math.math");
    reg.register_serde::<BoolMath>("octans.logic.boolean");
    reg.register_serde::<Compare>("octans.logic.compare");
    reg.register_serde::<FloatValue>("octans.math.value");
    reg.register_serde::<IntValue>("octans.math.integer");
    reg.register_serde::<BoolValue>("octans.logic.bool_value");
    reg.register_serde::<F32Value>("octans.value.f32");
    reg.register_serde::<I32Value>("octans.value.i32");
    reg.register_serde::<U8Value>("octans.value.u8");
    reg.register_serde::<U16Value>("octans.value.u16");
    reg.register_serde::<U32Value>("octans.value.u32");
    reg.register_serde::<U64Value>("octans.value.u64");
    reg.register_serde::<Time>("octans.math.time");
    reg.register_serde::<WhiteNoise>("octans.math.white_noise");
    reg.register_serde::<Clamp>("octans.math.clamp");
    reg.register_serde::<MapRange>("octans.math.map_range");
    reg.register_serde::<Mix>("octans.math.mix");
    reg.register_serde::<BoolToInt>("octans.convert.bool_to_int");
    reg.register_serde::<FloatToInt>("octans.convert.float_to_int");
    reg.register_serde::<IntToFloat>("octans.convert.int_to_float");
    reg.register_serde::<ByteToFloat>("octans.convert.byte_to_float");
    reg.register_serde::<FloatToByte>("octans.convert.float_to_byte");
}

pub fn register_math_catalog(cat: &mut Catalog) {
    cat.add(|| Math { op: "add".into() });
    cat.add(|| BoolMath { op: "and".into() });
    cat.add(|| Compare {
        op: "less".into(),
        epsilon: 1e-9,
    });
    cat.add(|| FloatValue { value: 0.0 });
    cat.add(|| IntValue { value: 0 });
    cat.add(|| BoolValue { value: false });
    cat.add(|| F32Value { value: 0.0 });
    cat.add(|| I32Value { value: 0 });
    cat.add(|| U8Value { value: 0 });
    cat.add(|| U16Value { value: 0 });
    cat.add(|| U32Value { value: 0 });
    cat.add(|| U64Value { value: 0 });
    cat.add(|| Time);
    cat.add(|| WhiteNoise { seed: 0 });
    cat.add(|| Clamp);
    cat.add(|| MapRange { clamp: true });
    cat.add(|| Mix);
    cat.add(|| BoolToInt);
    cat.add(|| FloatToInt);
    cat.add(|| IntToFloat);
    cat.add(|| ByteToFloat);
    cat.add(|| FloatToByte);
}
