//! `GroupIo` — the **Group Input / Group Output** nodes that make a group/zone's interface a
//! first-class part of its body graph (Blender's model), instead of a side-table of boundary
//! endpoints. A body's boundary now simply *points at one of these nodes' ports*:
//!
//! - A **Group Input** node is where a zone's inputs enter: the engine injects each boundary value
//!   at its (echoed) port, so inner nodes wire *from* its outputs.
//! - A **Group Output** node is where a zone's outputs leave: inner nodes wire *into* its inputs,
//!   and the caller reads the boundary value from its (echoed) output.
//!
//! Both are just **multi-port passthroughs** (echo each input to the same-named output). Because a
//! boundary already resolves to a concrete `(node, port)`, pointing it at a `GroupIo` node needs no
//! change to `Body`/`Loop`/`Map`/`BranchSwitch` — they inject/read exactly as before. The editor
//! draws only the *exposed* side (outputs for an input node, inputs for an output node) and lets
//! you wire/disconnect them like any node, which is the whole point: one uniform node path.

use crate::context::Context;
use crate::node::{Inputs, Node, Outputs, PortSpec};
use crate::value::TypeSpec;
use std::any::Any;

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// The node type id for a Group Input node.
pub const GROUP_INPUT_TYPE: &str = "octans.core.group_input";
/// The node type id for a Group Output node.
pub const GROUP_OUTPUT_TYPE: &str = "octans.core.group_output";

/// A Group Input (`input_role = true`) or Group Output (`false`) node: a dynamic multi-port
/// passthrough carrying a zone's interface. Ports are `(name, type)`; the type is scalar (a body's
/// per-lane boundary is scalar — `Map` vectorizes at the wrapper).
pub struct GroupIo {
    input_role: bool,
    ports: Vec<(&'static str, TypeSpec)>,
}

impl GroupIo {
    /// Build from `(name, type)` port specs. `input_role` picks Group Input vs Group Output — it
    /// only changes the type id + which side the editor exposes; both echo input → output.
    pub fn new(input_role: bool, ports: Vec<(String, TypeSpec)>) -> Self {
        Self {
            input_role,
            ports: ports.into_iter().map(|(n, t)| (leak(n), t)).collect(),
        }
    }

    /// Whether this is a Group Input (vs Output).
    pub fn is_input(&self) -> bool {
        self.input_role
    }

    /// The interface ports, in order.
    pub fn ports(&self) -> &[(&'static str, TypeSpec)] {
        &self.ports
    }
}

impl Node for GroupIo {
    fn node_type(&self) -> &'static str {
        if self.input_role {
            GROUP_INPUT_TYPE
        } else {
            GROUP_OUTPUT_TYPE
        }
    }

    fn to_json(&self) -> serde_json::Value {
        let ports: Vec<serde_json::Value> = self
            .ports
            .iter()
            .map(|(n, t)| serde_json::json!({ "name": n, "elem": t.id }))
            .collect();
        serde_json::json!({ "ports": ports })
    }

    fn inputs(&self) -> Vec<PortSpec> {
        // Optional so an unfed port (e.g. a Group Output socket you haven't wired yet) just
        // produces nothing, instead of skipping the whole node and losing the other ports.
        self.ports
            .iter()
            .map(|(n, t)| PortSpec::new(n, t.clone()).optional())
            .collect()
    }

    fn outputs(&self) -> Vec<PortSpec> {
        self.ports
            .iter()
            .map(|(n, t)| PortSpec::new(n, t.clone()))
            .collect()
    }

    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        inputs: &Inputs,
        outputs: &mut Outputs,
    ) {
        // Echo each port through (input → same-named output).
        for (n, _) in &self.ports {
            if let Some(v) = inputs.get_value(n) {
                outputs.set_value(n, v.clone());
            }
        }
    }
}

/// Build a `GroupIo` from a serialized config (`{ "ports": [{ "name", "elem" }] }`). `input_role`
/// selects the flavor. Used by the registry factories for the two type ids.
pub fn group_io_from_json(input_role: bool, cfg: &serde_json::Value) -> GroupIo {
    let ports = cfg
        .get("ports")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    let name = p.get("name")?.as_str()?.to_string();
                    let elem = p.get("elem")?.as_str()?.to_string();
                    Some((name, TypeSpec::scalar(leak(elem))))
                })
                .collect()
        })
        .unwrap_or_default();
    GroupIo::new(input_role, ports)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Graph;
    use crate::interp::Mira;
    use crate::prims::register_primitives;
    use crate::registry::Registry;
    use crate::value::Value;

    #[test]
    fn group_io_echoes_ports() {
        let mut reg = Registry::new();
        register_primitives(&mut reg);
        let mut g = Graph::new(reg);
        let gi = g.add(GroupIo::new(
            true,
            vec![("a".into(), TypeSpec::scalar("octans.f64"))],
        ));
        let go = g.add(GroupIo::new(
            false,
            vec![("a".into(), TypeSpec::scalar("octans.f64"))],
        ));
        // feed gi's input, wire its echoed output into go, read go's echoed output
        g.set_input_default(gi, "a", Value::new(7.0f64)).unwrap();
        g.connect(gi, "a", go, "a").unwrap();
        let mut e = Mira::compile(&g).unwrap();
        let t = e.run_tick(&g);
        assert_eq!(t.output(go, "a").unwrap().downcast_ref::<f64>(), Some(&7.0));
    }
}
