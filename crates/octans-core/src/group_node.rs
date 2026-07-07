//! `GroupNode` — a group instance as a SINGLE node (Blender's node-group semantics).
//!
//! Where [`Graph::add_group`](crate::Graph::add_group) *inlines* a template's children into the
//! parent graph, a `GroupNode` wraps the body whole: the node's ports are the template's
//! boundary ports, and each tick it injects its inputs, runs the body once, and emits the
//! boundary outputs. That makes a group placeable, movable, and replaceable like any other node
//! — and an editor can render the body inside it, exactly like a Loop or BranchSwitch container.

use crate::body::Body;
use crate::context::Context;
use crate::group::GroupTemplate;
use crate::node::{Inputs, Node, Outputs, PortSpec};
use crate::registry::Registry;
use std::any::Any;
use std::collections::HashMap;

pub struct GroupNode {
    body: Body,
}

impl GroupNode {
    /// Wrap a template's body as one node.
    pub fn group(template: &GroupTemplate) -> Self {
        Self {
            body: Body::from_group(template),
        }
    }
}

impl Node for GroupNode {
    fn node_type(&self) -> &'static str {
        "octans.core.group"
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
            .expect("GroupNode local state is the body's node states");
        let mut injected: HashMap<(usize, &'static str), crate::value::Value> = HashMap::new();
        for b in &self.body.inputs {
            injected.insert((b.node, b.port), inputs.value(b.name).clone());
        }
        let store = self.body.run(ctx, state, &injected);
        for b in &self.body.outputs {
            if let Some(v) = store.get(&(b.node, b.port)) {
                outputs.set_value(b.name, v.clone());
            }
        }
        // A group runs once per tick, so its interior portals are a per-tick z⁻ⁿ delay line
        // (like a top-level feedback) — advance them once, no reset.
        self.body.swap_portals();
    }
}
