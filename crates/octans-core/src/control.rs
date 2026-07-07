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
    fn control_ports(&self) -> &'static [&'static str] {
        &["select"]
    }
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "elem": self.elem.id, "arity": self.in_names.len() })
    }
    fn param_schema(&self) -> Option<crate::params::ParamSchema> {
        Some(crate::params::ParamSchema {
            fields: vec![
                crate::params::ParamField {
                    name: "elem",
                    doc: "Element type routed through this node.",
                    kind: crate::params::ParamKind::TypeId,
                },
                crate::params::ParamField {
                    name: "arity",
                    doc: "How many ports (rebuilding re-wires what still fits).",
                    kind: crate::params::ParamKind::Int {
                        min: Some(1.0),
                        max: Some(64.0),
                    },
                },
            ],
        })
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
/// Reserved boundary-input name: a loop-body input called `index` is the implicit iteration
/// counter (Blender's Repeat Input "Iteration" socket) — injected each pass, NOT a loop-through,
/// so it needs no paired output. Lets a body read the iteration without a separate `LoopIndex` node.
pub const LOOP_INDEX_PORT: &str = "index";

pub struct Loop {
    body: Body,
    count: usize,
    /// Boundary indices paired positionally after sorting each side by name (loop-through only —
    /// the `index` boundary is excluded).
    in_sorted: Vec<usize>,
    out_sorted: Vec<usize>,
    /// Boundary-input indices named `index` — injected with the iteration each pass, unpaired.
    index_inputs: Vec<usize>,
    /// Body-local indices of `LoopIndex` nodes (also injected with the iteration each pass).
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
        // The implicit `index` input(s) are injected, not looped-through, so exclude them from the
        // input/output pairing.
        let index_inputs: Vec<usize> = (0..body.inputs.len())
            .filter(|&i| body.inputs[i].name == LOOP_INDEX_PORT)
            .collect();
        let mut in_sorted: Vec<usize> = (0..body.inputs.len())
            .filter(|&i| body.inputs[i].name != LOOP_INDEX_PORT)
            .collect();
        assert_eq!(
            in_sorted.len(),
            body.outputs.len(),
            "Loop body needs matching loop-through input/output counts (each output feeds back \
             into its paired input; an `index` input is the implicit iteration counter, unpaired)"
        );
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
            index_inputs,
            index_nodes,
        }
    }
}

impl Node for Loop {
    fn node_type(&self) -> &'static str {
        "octans.core.loop"
    }
    fn control_ports(&self) -> &'static [&'static str] {
        &["count"]
    }
    fn inputs(&self) -> Vec<PortSpec> {
        // A `count` input (default = the construction count) lets the iteration count be wired
        // from upstream (Blender's Repeat Zone iterations socket). Unconnected → the default.
        let mut v = vec![PortSpec::with_default(
            "count",
            u32::type_spec(),
            Value::new(self.count as u32),
        )];
        v.extend(
            self.body
                .inputs
                .iter()
                .filter(|b| b.name != LOOP_INDEX_PORT)
                .map(|b| PortSpec::new(b.name, b.ty.clone())),
        );
        v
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

        // Iteration count: the wired/overridden `count` input if present, else the field.
        let count = inputs
            .get_value("count")
            .and_then(|v| v.downcast_ref::<u32>())
            .map(|c| *c as usize)
            .unwrap_or(self.count);

        // A loop is a bounded, deterministic computation: reset any interior feedback portals to
        // their seed so this tick's iterations don't continue the previous tick's delay line. The
        // portal then provides z⁻ⁿ across ITERATIONS (advanced by `swap_portals` below) — this is
        // what lets an iterative recurrence (e.g. Fibonacci) run inside the loop.
        self.body.reset_portals();

        for iter in 0..count {
            let mut injected: HashMap<(usize, &'static str), Value> = HashMap::new();
            for (k, &i) in self.in_sorted.iter().enumerate() {
                let b = &self.body.inputs[i];
                injected.insert((b.node, b.port), vals[k].clone());
            }
            for &n in &self.index_nodes {
                injected.insert((n, "i"), Value::new(iter as f64));
            }
            // Implicit `index` boundary input(s): inject the iteration into their inner endpoints.
            for &ii in &self.index_inputs {
                let b = &self.body.inputs[ii];
                injected.insert((b.node, b.port), Value::new(iter as f64));
            }
            let store = self.body.run(ctx, state, &injected);
            for (k, &o) in self.out_sorted.iter().enumerate() {
                let b = &self.body.outputs[o];
                vals[k] = store
                    .get(&(b.node, b.port))
                    .cloned()
                    .expect("loop body produced its output");
            }
            // Advance interior portals so the next iteration's read sees this iteration's write.
            self.body.swap_portals();
        }
        for (k, &o) in self.out_sorted.iter().enumerate() {
            outputs.set_value(self.body.outputs[o].name, vals[k].clone());
        }
    }
}

/// A **Simulation Zone**: like a [`Loop`] but the state persists ACROSS ticks instead of being a
/// bounded per-tick iteration. Each output feeds back into its paired input on the *next* tick;
/// the body runs once per tick, and the boundary inputs only SEED the state on the first tick (or
/// whenever the `reset` control input is true). Interior feedback portals are continuous (a z⁻ⁿ
/// across ticks) — no per-tick reset, the opposite of `Loop`. This is the packaged form of a
/// top-level feedback loop: a stepping simulation (integrators, controllers, cellular automata).
pub struct SimZone {
    body: Body,
    in_sorted: Vec<usize>,
    out_sorted: Vec<usize>,
}

struct SimState {
    seeded: bool,
    vals: Vec<Value>,
    body: Vec<Box<dyn Any + Send>>,
}

impl SimZone {
    pub fn group(template: &GroupTemplate) -> Self {
        Self::from_body(Body::from_group(template))
    }

    fn from_body(body: Body) -> Self {
        assert!(
            !body.inputs.is_empty(),
            "SimZone body needs at least one input"
        );
        assert_eq!(
            body.inputs.len(),
            body.outputs.len(),
            "SimZone needs matching input/output counts (each output is fed back to its paired \
             input next tick)"
        );
        let mut in_sorted: Vec<usize> = (0..body.inputs.len()).collect();
        in_sorted.sort_by_key(|&i| body.inputs[i].name);
        let mut out_sorted: Vec<usize> = (0..body.outputs.len()).collect();
        out_sorted.sort_by_key(|&i| body.outputs[i].name);
        for (&i, &o) in in_sorted.iter().zip(&out_sorted) {
            assert!(
                body.inputs[i].ty == body.outputs[o].ty,
                "SimZone pair `{}` -> `{}`: types must match (the output feeds back as the input)",
                body.outputs[o].name,
                body.inputs[i].name,
            );
        }
        Self {
            body,
            in_sorted,
            out_sorted,
        }
    }
}

impl Node for SimZone {
    fn node_type(&self) -> &'static str {
        "octans.core.sim"
    }
    fn control_ports(&self) -> &'static [&'static str] {
        &["reset"]
    }
    fn inputs(&self) -> Vec<PortSpec> {
        // `reset` re-seeds the state from the boundary inputs this tick (default false).
        let mut v = vec![PortSpec::with_default(
            "reset",
            bool::type_spec(),
            Value::new(false),
        )];
        v.extend(
            self.body
                .inputs
                .iter()
                .map(|b| PortSpec::new(b.name, b.ty.clone())),
        );
        v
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
        Box::new(SimState {
            seeded: false,
            vals: Vec::new(),
            body: self.body.new_state(),
        })
    }
    fn process(&self, ctx: &Context, local: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        let st = local
            .downcast_mut::<SimState>()
            .expect("SimZone local state is a SimState");

        let reset = inputs
            .get_value("reset")
            .and_then(|v| v.downcast_ref::<bool>())
            .copied()
            .unwrap_or(false);

        // Seed the persistent state from the boundary inputs on the first tick (or on `reset`).
        if !st.seeded || reset {
            st.vals = self
                .in_sorted
                .iter()
                .map(|&i| inputs.value(self.body.inputs[i].name).clone())
                .collect();
            st.seeded = true;
        }

        let mut injected: HashMap<(usize, &'static str), Value> = HashMap::new();
        for (k, &i) in self.in_sorted.iter().enumerate() {
            let b = &self.body.inputs[i];
            injected.insert((b.node, b.port), st.vals[k].clone());
        }
        let store = self.body.run(ctx, &mut st.body, &injected);
        for (k, &o) in self.out_sorted.iter().enumerate() {
            let b = &self.body.outputs[o];
            st.vals[k] = store
                .get(&(b.node, b.port))
                .cloned()
                .expect("sim body produced its output");
        }
        // Interior portals are a continuous cross-tick delay line (no reset).
        self.body.swap_portals();
        for (k, &o) in self.out_sorted.iter().enumerate() {
            outputs.set_value(self.body.outputs[o].name, st.vals[k].clone());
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

/// Builder for a [`BranchSwitch`]; add branches (bodies with one shared boundary signature),
/// then `build`.
#[derive(Default)]
pub struct BranchSwitchBuilder {
    names: Vec<&'static str>,
    bodies: Vec<Body>,
}

impl BranchSwitchBuilder {
    /// Add a branch that is a single node.
    pub fn node(mut self, name: &'static str, n: impl Node + 'static) -> Self {
        self.names.push(name);
        self.bodies.push(Body::from_node(Box::new(n)));
        self
    }

    /// Add a branch that is a whole group/subgraph.
    pub fn group(mut self, name: &'static str, template: &GroupTemplate) -> Self {
        self.names.push(name);
        self.bodies.push(Body::from_group(template));
        self
    }

    pub fn build(self) -> BranchSwitch {
        assert!(
            !self.bodies.is_empty(),
            "a BranchSwitch needs at least one branch"
        );
        for (i, b) in self.bodies.iter().enumerate().skip(1) {
            assert!(
                b.same_signature(&self.bodies[0]),
                "BranchSwitch branch `{}` has a different boundary signature than `{}`",
                self.names[i],
                self.names[0]
            );
        }
        BranchSwitch {
            names: self.names,
            branches: self.bodies,
        }
    }
}

/// A **control-flow** switch over whole sub-graphs (LEGO-Mindstorms style): N branches sharing
/// one boundary signature, and a `select` **data input** choosing which branch runs this tick.
/// Only the selected branch executes; every branch keeps its own state across ticks.
///
/// Contrast with [`Switch`] (route one of N *values*) and
/// [`Strategy`](crate::Strategy) (interchangeable implementations selected by a *handle*, for
/// the autotuner). Here selection is part of the dataflow itself.
pub struct BranchSwitch {
    names: Vec<&'static str>,
    branches: Vec<Body>,
}

impl BranchSwitch {
    pub fn builder() -> BranchSwitchBuilder {
        BranchSwitchBuilder::default()
    }

    /// Branch names, in declaration order (e.g. for a tabbed UI).
    pub fn branch_names(&self) -> &[&'static str] {
        &self.names
    }
}

impl Node for BranchSwitch {
    fn node_type(&self) -> &'static str {
        "octans.core.branch_switch"
    }
    fn control_ports(&self) -> &'static [&'static str] {
        &["select"]
    }

    fn inputs(&self) -> Vec<PortSpec> {
        let mut ports = vec![PortSpec::with_default(
            "select",
            u32::type_spec(),
            Value::new(0u32),
        )];
        ports.extend(
            self.branches[0]
                .inputs
                .iter()
                .map(|b| PortSpec::new(b.name, b.ty.clone())),
        );
        ports
    }

    fn outputs(&self) -> Vec<PortSpec> {
        self.branches[0]
            .outputs
            .iter()
            .map(|b| PortSpec::new(b.name, b.ty.clone()))
            .collect()
    }

    fn prepare(&self, registry: &Registry) {
        for b in &self.branches {
            b.prepare(registry);
        }
    }

    /// One state set per branch, so switching never loses a branch's state.
    fn new_local(&self) -> Box<dyn Any + Send> {
        Box::new(
            self.branches
                .iter()
                .map(|b| b.new_state())
                .collect::<Vec<Vec<Box<dyn Any + Send>>>>(),
        )
    }

    fn process(&self, ctx: &Context, local: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        let sel = (*inputs.get::<u32>("select") as usize).min(self.branches.len() - 1);
        let states = local
            .downcast_mut::<Vec<Vec<Box<dyn Any + Send>>>>()
            .expect("BranchSwitch local state is per-branch state sets");
        let body = &self.branches[sel];

        let mut injected: HashMap<(usize, &'static str), Value> = HashMap::new();
        for b in &body.inputs {
            injected.insert((b.node, b.port), inputs.value(b.name).clone());
        }
        let store = body.run(ctx, &mut states[sel], &injected);
        for b in &body.outputs {
            if let Some(v) = store.get(&(b.node, b.port)) {
                outputs.set_value(b.name, v.clone());
            }
        }
        body.swap_portals(); // per-tick z⁻ⁿ in the branch that ran
    }
}

/// A **boolean** control-flow switch: an if/else zone. Exactly two branches sharing one boundary
/// signature — index 0 is the `false` branch, index 1 the `true` branch — with a `select: bool`
/// data input choosing which runs this tick. The two-case sugar over [`BranchSwitch`]; each branch
/// keeps its own state across ticks.
pub struct BoolSwitch {
    names: Vec<&'static str>,
    branches: Vec<Body>,
}

impl BoolSwitch {
    pub fn builder() -> BoolSwitchBuilder {
        BoolSwitchBuilder::default()
    }

    /// Branch names — `[false-branch, true-branch]`.
    pub fn branch_names(&self) -> &[&'static str] {
        &self.names
    }
}

impl Node for BoolSwitch {
    fn node_type(&self) -> &'static str {
        "octans.core.bool_switch"
    }
    fn control_ports(&self) -> &'static [&'static str] {
        &["select"]
    }

    fn inputs(&self) -> Vec<PortSpec> {
        let mut ports = vec![PortSpec::with_default(
            "select",
            bool::type_spec(),
            Value::new(false),
        )];
        ports.extend(
            self.branches[0]
                .inputs
                .iter()
                .map(|b| PortSpec::new(b.name, b.ty.clone())),
        );
        ports
    }

    fn outputs(&self) -> Vec<PortSpec> {
        self.branches[0]
            .outputs
            .iter()
            .map(|b| PortSpec::new(b.name, b.ty.clone()))
            .collect()
    }

    fn prepare(&self, registry: &Registry) {
        for b in &self.branches {
            b.prepare(registry);
        }
    }

    fn new_local(&self) -> Box<dyn Any + Send> {
        Box::new(
            self.branches
                .iter()
                .map(|b| b.new_state())
                .collect::<Vec<Vec<Box<dyn Any + Send>>>>(),
        )
    }

    fn process(&self, ctx: &Context, local: &mut dyn Any, inputs: &Inputs, outputs: &mut Outputs) {
        let sel = usize::from(*inputs.get::<bool>("select"));
        let states = local
            .downcast_mut::<Vec<Vec<Box<dyn Any + Send>>>>()
            .expect("BoolSwitch local state is per-branch state sets");
        let body = &self.branches[sel];

        let mut injected: HashMap<(usize, &'static str), Value> = HashMap::new();
        for b in &body.inputs {
            injected.insert((b.node, b.port), inputs.value(b.name).clone());
        }
        let store = body.run(ctx, &mut states[sel], &injected);
        for b in &body.outputs {
            if let Some(v) = store.get(&(b.node, b.port)) {
                outputs.set_value(b.name, v.clone());
            }
        }
        body.swap_portals(); // per-tick z⁻ⁿ in the branch that ran
    }
}

/// Builder for a [`BoolSwitch`]: add the `false` branch then the `true` branch, then `build`.
#[derive(Default)]
pub struct BoolSwitchBuilder {
    names: Vec<&'static str>,
    bodies: Vec<Body>,
}

impl BoolSwitchBuilder {
    /// Add a branch that is a single node (first added = the `false` branch).
    pub fn node(mut self, name: &'static str, n: impl Node + 'static) -> Self {
        self.names.push(name);
        self.bodies.push(Body::from_node(Box::new(n)));
        self
    }

    /// Add a branch that is a whole group/subgraph (first added = the `false` branch).
    pub fn group(mut self, name: &'static str, template: &GroupTemplate) -> Self {
        self.names.push(name);
        self.bodies.push(Body::from_group(template));
        self
    }

    pub fn build(self) -> BoolSwitch {
        assert_eq!(
            self.bodies.len(),
            2,
            "a BoolSwitch needs exactly two branches (false, true)"
        );
        assert!(
            self.bodies[1].same_signature(&self.bodies[0]),
            "BoolSwitch branch `{}` has a different boundary signature than `{}`",
            self.names[1],
            self.names[0]
        );
        BoolSwitch {
            names: self.names,
            branches: self.bodies,
        }
    }
}
