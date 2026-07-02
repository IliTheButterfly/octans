//! Control-flow base nodes: `Switch` (route one of N inputs) and `Loop` (bounded iteration of a
//! body). Two of R1's base components.

use crate::body::Body;
use crate::context::Context;
use crate::group::GroupTemplate;
use crate::node::{Inputs, Node, Outputs, PortSpec};
use crate::registry::Registry;
use crate::value::{RegisteredType, TypeSpec, Value};
use std::any::Any;
use std::collections::HashMap;

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Forward one of N inputs (`in0..in{N-1}`) to `out`, chosen by the `select: u32` input.
/// (All inputs are still evaluated upstream; `Switch` only routes the value. To run only the
/// selected *computation*, use a `Strategy`.)
pub struct Switch {
    elem: TypeSpec,
    in_names: Vec<&'static str>,
}

impl Switch {
    pub fn new<T: RegisteredType>(n: usize) -> Self {
        Self::new_dyn(T::type_spec(), n)
    }

    /// Construct with a runtime-chosen element type (see [`Gather::new_dyn`](crate::Gather::new_dyn)).
    pub fn new_dyn(elem: TypeSpec, n: usize) -> Self {
        Self {
            elem,
            in_names: (0..n).map(|i| leak(format!("in{i}"))).collect(),
        }
    }
}

impl Node for Switch {
    fn node_type(&self) -> &'static str {
        "octans.core.switch"
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "elem": self.elem.id, "arity": self.in_names.len() })
    }
    fn inputs(&self) -> Vec<PortSpec> {
        let mut v = vec![PortSpec::new(
            "select",
            TypeSpec::scalar(<u32 as RegisteredType>::ID),
        )];
        v.extend(
            self.in_names
                .iter()
                .map(|&n| PortSpec::new(n, self.elem.clone())),
        );
        v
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
        let sel =
            (*inputs.get::<u32>("select") as usize).min(self.in_names.len().saturating_sub(1));
        let v = inputs.value(self.in_names[sel]).clone();
        outputs.set_value("out", v);
    }
}

/// Apply a body `count` times, threading each output back into its paired input on the next
/// iteration (a repeat zone). The body may carry **multiple** loop-through values: boundary
/// inputs and outputs are paired by sorted-name order and must match pairwise in count and type.
/// A [`LoopIndex`] node inside the body receives the current iteration number.
pub struct Loop {
    body: Body,
    count: usize,
    /// Boundary indices paired positionally after sorting each side by name.
    in_sorted: Vec<usize>,
    out_sorted: Vec<usize>,
    /// Body-local indices of `LoopIndex` nodes (injected with the iteration each pass).
    index_nodes: Vec<usize>,
}

impl Loop {
    pub fn new(count: usize, inner: impl Node + 'static) -> Self {
        Self::from_body(Body::from_node(Box::new(inner)), count)
    }

    pub fn group(count: usize, template: &GroupTemplate) -> Self {
        Self::from_body(Body::from_group(template), count)
    }

    fn from_body(body: Body, count: usize) -> Self {
        assert!(
            !body.inputs.is_empty(),
            "Loop body needs at least one input"
        );
        assert_eq!(
            body.inputs.len(),
            body.outputs.len(),
            "Loop body needs matching input/output counts (each output feeds back into its \
             paired input)"
        );
        let mut in_sorted: Vec<usize> = (0..body.inputs.len()).collect();
        in_sorted.sort_by_key(|&i| body.inputs[i].name);
        let mut out_sorted: Vec<usize> = (0..body.outputs.len()).collect();
        out_sorted.sort_by_key(|&i| body.outputs[i].name);
        for (&i, &o) in in_sorted.iter().zip(&out_sorted) {
            assert!(
                body.inputs[i].ty == body.outputs[o].ty,
                "Loop pair `{}` -> `{}`: types must match (the output feeds back as the input)",
                body.outputs[o].name,
                body.inputs[i].name,
            );
        }
        let index_nodes = body.find_nodes(LOOP_INDEX_TYPE);
        Self {
            body,
            count,
            in_sorted,
            out_sorted,
            index_nodes,
        }
    }
}

impl Node for Loop {
    fn node_type(&self) -> &'static str {
        "octans.core.loop"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        self.body
            .inputs
            .iter()
            .map(|b| PortSpec::new(b.name, b.ty.clone()))
            .collect()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        self.body
            .outputs
            .iter()
            .map(|b| PortSpec::new(b.name, b.ty.clone()))
            .collect()
    }
    fn prepare(&self, registry: &Registry) {
        self.body.prepare(registry);
    }
    fn new_local(&self) -> Box<dyn Any + Send> {
        Box::new(self.body.new_state())
    }
    fn process(&self, ctx: &Context, local: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        let state = local
            .downcast_mut::<Vec<Box<dyn Any + Send>>>()
            .expect("Loop local state is the body's state set");

        // Current loop-through values, in pair (sorted-name) order.
        let mut vals: Vec<Value> = self
            .in_sorted
            .iter()
            .map(|&i| inputs.value(self.body.inputs[i].name).clone())
            .collect();

        for iter in 0..self.count {
            let mut injected: HashMap<(usize, &'static str), Value> = HashMap::new();
            for (k, &i) in self.in_sorted.iter().enumerate() {
                let b = &self.body.inputs[i];
                injected.insert((b.node, b.port), vals[k].clone());
            }
            for &n in &self.index_nodes {
                injected.insert((n, "i"), Value::new(iter as f64));
            }
            let store = self.body.run(ctx, state, &injected);
            for (k, &o) in self.out_sorted.iter().enumerate() {
                let b = &self.body.outputs[o];
                vals[k] = store
                    .get(&(b.node, b.port))
                    .cloned()
                    .expect("loop body produced its output");
            }
        }
        for (k, &o) in self.out_sorted.iter().enumerate() {
            outputs.set_value(self.body.outputs[o].name, vals[k].clone());
        }
    }
}

/// Stable id of the loop-iteration source node.
pub const LOOP_INDEX_TYPE: &str = "octans.core.loop_index";

/// Emits the current [`Loop`] iteration (0-based, as `f64`) when placed inside a loop body; at
/// the top level (or under `Map`) it emits its `i` input's value (default `0`).
pub struct LoopIndex;

impl Node for LoopIndex {
    fn node_type(&self) -> &'static str {
        LOOP_INDEX_TYPE
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::with_default(
            "i",
            f64::type_spec(),
            Value::new(0.0f64),
        )]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new("value", f64::type_spec())]
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({})
    }
    fn process(&self, _ctx: &Context, _l: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        outputs.set_value("value", inputs.value("i").clone());
    }
}
