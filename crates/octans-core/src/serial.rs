//! Graph (de)serialization — the **IR as data**.
//!
//! A [`Graph`] is a live object graph; its serializable form is a [`GraphSpec`]: each node as a
//! `(type-id, config-json)` pair plus the edges. To rebuild a graph you supply a [`NodeRegistry`]
//! that maps a node-type-id to a factory `config -> Box<dyn Node>`. The same spec is what a
//! future codegen backend lowers.
//!
//! v1 covers graphs of plain registered nodes. Closure-carrying constructs (`Map`/`Strategy`/
//! `group` bodies) and `Portal`s aren't captured yet — their `to_json` is `null`.

use crate::graph::{ConnectError, Graph};
use crate::node::Node;
use crate::registry::Registry;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct NodeSpec {
    #[serde(rename = "type")]
    pub type_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub config: serde_json::Value,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EdgeSpec {
    pub from: usize,
    pub from_port: String,
    pub to: usize,
    pub to_port: String,
}

/// A per-instance input-port value ("typed into the socket"), serialized via the type's
/// registered `Serializer`.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct DefaultSpec {
    pub node: usize,
    pub port: String,
    pub value: serde_json::Value,
}

/// A first-class feedback pair (z⁻¹): reader/writer node slots, the element type, and the
/// initial value (serialized via the type's registered `Serializer`).
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct PortalSpec {
    pub reader: usize,
    pub writer: usize,
    pub elem: String,
    pub initial: serde_json::Value,
    /// Delay depth `n` in z⁻ⁿ (a read yields the value written `n` ticks ago). Defaults to 1 so
    /// older saves (which had only z⁻¹) still load.
    #[serde(default = "portal_depth_default")]
    pub depth: usize,
}

fn portal_depth_default() -> usize {
    1
}

/// The serializable form of a graph.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct GraphSpec {
    pub nodes: Vec<NodeSpec>,
    pub edges: Vec<EdgeSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<DefaultSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub portals: Vec<PortalSpec>,
}

/// One boundary port of a [`BodySpec`]: the group port `name` splices to `(node, port)` inside.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct BoundarySpec {
    pub name: String,
    pub node: usize,
    pub port: String,
}

/// A group body **as data**: child nodes, internal edges, and boundary ports. This is what an
/// editor authors (and serializes) instead of a Rust closure — lower it to a live
/// [`GroupTemplate`](crate::GroupTemplate) with
/// [`GroupTemplate::from_spec`](crate::GroupTemplate::from_spec).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BodySpec {
    pub nodes: Vec<NodeSpec>,
    pub edges: Vec<EdgeSpec>,
    pub inputs: Vec<BoundarySpec>,
    pub outputs: Vec<BoundarySpec>,
    /// Per-instance socket values on body-internal ports (same shape as `GraphSpec.defaults`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defaults: Vec<DefaultSpec>,
    /// Feedback (z⁻¹) portals INSIDE the body — reader/writer node indices + element type. Without
    /// this a portal placed in a group/loop body is lost on capture (its reader/writer have no
    /// factory), wiping the body on the next rebuild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub portals: Vec<PortalSpec>,
}

type Factory = Box<dyn Fn(&serde_json::Value) -> Box<dyn Node> + Send + Sync>;

/// Maps a node-type-id to a factory that builds the node from its config JSON.
#[derive(Default)]
pub struct NodeRegistry {
    factories: HashMap<String, Factory>,
}

impl NodeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        type_id: &str,
        factory: impl Fn(&serde_json::Value) -> Box<dyn Node> + Send + Sync + 'static,
    ) {
        self.factories
            .insert(type_id.to_string(), Box::new(factory));
    }

    /// Register a `serde`-deserializable node by type id (config is `serde_json::from_value`'d).
    pub fn register_serde<T>(&mut self, type_id: &str)
    where
        T: Node + serde::de::DeserializeOwned + 'static,
    {
        self.register(type_id, |cfg| {
            Box::new(serde_json::from_value::<T>(cfg.clone()).expect("node config deserializes"))
        });
    }

    /// Build a node from its type id + config, if a factory is registered.
    pub fn build(&self, type_id: &str, config: &serde_json::Value) -> Option<Box<dyn Node>> {
        self.factories.get(type_id).map(|f| f(config))
    }
}

#[derive(Debug)]
pub enum BuildError {
    UnknownNodeType(String),
    Connect(ConnectError),
    /// A `defaults` entry names a missing node/port, or its type has no JSON deserializer.
    BadDefault {
        node: usize,
        port: String,
    },
}

impl Graph {
    /// Capture this graph as a [`GraphSpec`] (nodes + edges; see module note on what's covered).
    pub fn to_spec(&self) -> GraphSpec {
        let nodes = self
            .nodes
            .iter()
            .map(|n| NodeSpec {
                type_id: n.node_type().to_string(),
                config: n.to_json(),
            })
            .collect();
        let edges = self
            .edges
            .iter()
            .map(|e| EdgeSpec {
                from: e.from_node,
                from_port: e.from_port.to_string(),
                to: e.to_node,
                to_port: e.to_port.to_string(),
            })
            .collect();
        // Per-instance socket values, via the type registry's serializers (unserializable
        // types are skipped — best effort, like node configs).
        let mut defaults: Vec<DefaultSpec> = self
            .input_defaults
            .iter()
            .filter_map(|((nid, port), value)| {
                let ty = self
                    .nodes
                    .get(*nid)?
                    .inputs()
                    .into_iter()
                    .find(|p| p.name == *port)?
                    .ty;
                let json = self.registry.serializer(ty.id)?(value)?;
                Some(DefaultSpec {
                    node: *nid,
                    port: port.to_string(),
                    value: json,
                })
            })
            .collect();
        defaults.sort_by(|a, b| (a.node, &a.port).cmp(&(b.node, &b.port)));
        // First-class feedback pairs (skipped when the element type has no serializer — those
        // fail the eventual load with a precise UnknownNodeType on the portal node).
        let portals: Vec<PortalSpec> = self
            .feedback_recs
            .iter()
            .filter_map(|r| {
                let initial = self.registry.serializer(r.ty.id)?(&r.initial)?;
                Some(PortalSpec {
                    reader: r.reader,
                    writer: r.writer,
                    elem: r.ty.id.to_string(),
                    initial,
                    depth: r.portal.depth(),
                })
            })
            .collect();
        GraphSpec {
            nodes,
            edges,
            defaults,
            portals,
        }
    }
}

impl GraphSpec {
    /// Rebuild a runnable [`Graph`]: construct each node via `factories`, then re-make every edge
    /// (which re-runs connect-time type checking against `registry`).
    pub fn build(&self, registry: Registry, factories: &NodeRegistry) -> Result<Graph, BuildError> {
        let mut g = Graph::new(registry);
        // Reconstruct feedback portals first: their reader/writer node slots bypass the
        // factories (a portal pair shares a runtime handle no factory can produce).
        let mut roles: HashMap<usize, (usize, bool)> = HashMap::new();
        let mut rebuilt: Vec<(
            crate::portal::Portal,
            crate::value::TypeSpec,
            crate::value::Value,
        )> = Vec::new();
        for (k, ps) in self.portals.iter().enumerate() {
            let elem: &'static str = Box::leak(ps.elem.clone().into_boxed_str());
            let ty = crate::value::TypeSpec::scalar(elem);
            let initial = g
                .registry()
                .deserializer(elem)
                .and_then(|de| de(&ps.initial))
                .ok_or_else(|| BuildError::UnknownNodeType(format!("portal<{}>", ps.elem)))?;
            let portal = crate::portal::Portal::with_depth(ty.clone(), initial.clone(), ps.depth);
            roles.insert(ps.reader, (k, true));
            roles.insert(ps.writer, (k, false));
            rebuilt.push((portal, ty, initial));
        }
        for (idx, ns) in self.nodes.iter().enumerate() {
            if let Some(&(k, is_reader)) = roles.get(&idx) {
                let portal = &rebuilt[k].0;
                if is_reader {
                    g.add_boxed(Box::new(portal.reader("value")));
                } else {
                    g.add_boxed(Box::new(portal.writer("value")));
                }
                continue;
            }
            let node = factories
                .build(&ns.type_id, &ns.config)
                .ok_or_else(|| BuildError::UnknownNodeType(ns.type_id.clone()))?;
            g.add_boxed(node);
        }
        // Register the rebuilt portals as first-class feedback (re-saveable) and as live portals.
        for (k, ps) in self.portals.iter().enumerate() {
            let (portal, ty, initial) = &rebuilt[k];
            g.portals.push(portal.clone());
            g.feedback_recs.push(crate::graph::FeedbackRec {
                reader: ps.reader,
                writer: ps.writer,
                ty: ty.clone(),
                initial: initial.clone(),
                portal: portal.clone(),
            });
        }
        for es in &self.edges {
            g.connect(
                crate::graph::NodeId(es.from),
                &es.from_port,
                crate::graph::NodeId(es.to),
                &es.to_port,
            )
            .map_err(BuildError::Connect)?;
        }
        for ds in &self.defaults {
            let Some(ty) = g
                .node(crate::graph::NodeId(ds.node))
                .and_then(|n| n.inputs().into_iter().find(|p| p.name == ds.port))
                .map(|p| p.ty)
            else {
                continue;
            };
            if let Some(de) = g.registry().deserializer(ty.id) {
                if let Some(value) = de(&ds.value) {
                    let _ = g.set_input_default(crate::graph::NodeId(ds.node), &ds.port, value);
                }
            }
        }
        Ok(g)
    }
}
