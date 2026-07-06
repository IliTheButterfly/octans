//! The editable graph: node instances + typed connections.
//!
//! `connect` performs **connect-time type checking** and returns a diagnostic that points at
//! the offending nodes/ports — the perennial gap in every previous attempt
//! (`IncompatibleTypes` was defined but never enforced). Here it is enforced from day one.

use crate::context::Context;
use crate::node::{Inputs, Node, Outputs, PortSpec};
use crate::portal::Portal;
use crate::registry::Registry;
use crate::value::{TypeSpec, Value};
use std::any::Any;

/// Node-type id of the inert placeholder left behind by [`Graph::remove_node`].
pub const TOMBSTONE_TYPE: &str = "octans.core.tombstone";

/// A removed node's placeholder: no ports, does nothing. Replacing a removed node with this keeps
/// every other `NodeId` valid (they are positional indices), so deletion never renumbers.
pub(crate) struct Tombstone;

/// Build a tombstone node (a portless no-op). Public so a `NodeRegistry` can register a factory
/// for [`TOMBSTONE_TYPE`] — otherwise a saved graph that ever had a node deleted couldn't load
/// back (the tombstone slot must survive to keep positional `NodeId`s stable).
pub fn tombstone() -> Box<dyn Node> {
    Box::new(Tombstone)
}

impl Node for Tombstone {
    fn node_type(&self) -> &'static str {
        TOMBSTONE_TYPE
    }
    fn inputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn process(&self, _: &Context, _: &mut dyn Any, _: &Inputs, _: &mut Outputs) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId(pub usize);

pub(crate) struct Edge {
    pub from_node: usize,
    pub from_port: &'static str,
    pub to_node: usize,
    pub to_port: &'static str,
}

/// A read-only view of one connection, for introspection by tooling (e.g. the GUI) that lives
/// outside this crate. Exposes [`NodeId`]s rather than the engine-internal positional indices.
#[derive(Clone, Copy, Debug)]
pub struct EdgeView {
    pub from: NodeId,
    pub from_port: &'static str,
    pub to: NodeId,
    pub to_port: &'static str,
}

/// A connection failure, carrying the ids/ports needed to light up the right node in a UI.
#[derive(Debug)]
pub enum ConnectError {
    NoSuchOutput {
        node: NodeId,
        port: String,
    },
    NoSuchInput {
        node: NodeId,
        port: String,
    },
    UnregisteredType {
        id: &'static str,
    },
    TypeMismatch {
        from_node: NodeId,
        from: TypeSpec,
        to_node: NodeId,
        to: TypeSpec,
    },
}

pub struct Graph {
    pub(crate) registry: Registry,
    pub(crate) nodes: Vec<Box<dyn Node>>,
    pub(crate) edges: Vec<Edge>,
    pub(crate) portals: Vec<Portal>,
    /// Per-instance values for unconnected input ports, keyed by `(node, port)`. Read each tick
    /// (before the port-spec default), so editing one is a live tweak — no recompile.
    pub(crate) input_defaults: std::collections::HashMap<(usize, &'static str), Value>,
    /// First-class feedback pairs created via [`add_feedback`](Graph::add_feedback) — the
    /// editor-facing, serializable form of portals.
    pub(crate) feedback_recs: Vec<FeedbackRec>,
    /// Muted (bypassed) nodes, by index. A muted node's `process` is skipped; instead each of its
    /// outputs takes the value of the first type-compatible input (Blender's "internal links").
    pub(crate) muted: std::collections::HashSet<usize>,
}

/// Bookkeeping for one editor-created feedback pair (reader + writer around one portal).
pub(crate) struct FeedbackRec {
    pub reader: usize,
    pub writer: usize,
    pub ty: TypeSpec,
    pub initial: Value,
    pub portal: Portal,
}

impl Graph {
    pub fn new(registry: Registry) -> Self {
        Self {
            registry,
            nodes: Vec::new(),
            edges: Vec::new(),
            portals: Vec::new(),
            input_defaults: std::collections::HashMap::new(),
            feedback_recs: Vec::new(),
            muted: std::collections::HashSet::new(),
        }
    }

    /// Mute (bypass) or unmute a node. A muted node skips `process`; each output is fed by the
    /// first input whose type is compatible (else that output produces nothing → downstream
    /// skips). Live — no recompile needed.
    pub fn set_muted(&mut self, node: NodeId, muted: bool) {
        if muted {
            self.muted.insert(node.0);
        } else {
            self.muted.remove(&node.0);
        }
    }

    pub fn is_muted(&self, node: NodeId) -> bool {
        self.muted.contains(&node.0)
    }

    /// The muted node indices (for serialization / the GUI).
    pub fn muted_nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.muted.iter().map(|&i| NodeId(i))
    }

    pub fn add(&mut self, node: impl Node + 'static) -> NodeId {
        self.nodes.push(Box::new(node));
        NodeId(self.nodes.len() - 1)
    }

    /// Add an already-boxed node (e.g. one built by a deserialization factory).
    pub fn add_boxed(&mut self, node: Box<dyn Node>) -> NodeId {
        self.nodes.push(node);
        NodeId(self.nodes.len() - 1)
    }

    /// Create a temporal feedback slot (z⁻¹). Use the returned [`Portal`] to make matching
    /// reader/writer nodes (`portal.reader(..)` / `portal.writer(..)`); the interpreter swaps
    /// it at each tick boundary so reads see the previous tick's write.
    pub fn add_portal(&mut self, ty: TypeSpec, initial: Value) -> Portal {
        let p = Portal::new(ty, initial);
        self.portals.push(p.clone());
        p
    }

    pub fn connect(
        &mut self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> Result<(), ConnectError> {
        let edge = make_edge(&self.registry, &self.nodes, from, from_port, to, to_port)?;
        self.edges.push(edge);
        Ok(())
    }

    /// Validate a prospective connection without mutating the graph (same rules as `connect`).
    /// Lets a UI check a wire before committing — e.g. to refuse it, or to replace an existing
    /// edge only when the new one is actually valid.
    pub fn can_connect(
        &self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> Result<(), ConnectError> {
        make_edge(&self.registry, &self.nodes, from, from_port, to, to_port).map(|_| ())
    }

    /// Replace a node in place, keeping its `NodeId` and its edges. Intended for parameter edits
    /// (which don't change a node's ports). If the new node's ports differ, stale edges may
    /// reference missing ports — that surfaces as a compile error, not corruption.
    pub fn replace_node(&mut self, id: NodeId, node: Box<dyn Node>) {
        if let Some(slot) = self.nodes.get_mut(id.0) {
            *slot = node;
        }
    }

    /// Remove a node, replacing it with an inert [`Tombstone`] and dropping every edge that touched
    /// it. Tombstoning keeps all other `NodeId`s valid — deletion must never renumber, since ids
    /// are positional indices that edges and engine state key on. The freed slot is not reused.
    pub fn remove_node(&mut self, id: NodeId) {
        if id.0 >= self.nodes.len() {
            return;
        }
        self.edges
            .retain(|e| e.from_node != id.0 && e.to_node != id.0);
        self.nodes[id.0] = Box::new(Tombstone);
    }

    /// Drop every edge touching `id` that no longer fits the node — its port vanished or the
    /// port's type stopped matching the far end (after a port-changing rebuild like an arity or
    /// element-type edit). Returns the removed edges as `(from, from_port, to, to_port)` so an
    /// editor can record them for undo.
    pub fn prune_orphan_edges(&mut self, id: NodeId) -> Vec<(NodeId, String, NodeId, String)> {
        let mut removed = Vec::new();
        let nodes = &self.nodes;
        let port_ok = |e: &Edge| -> bool {
            let (Some(from), Some(to)) = (nodes.get(e.from_node), nodes.get(e.to_node)) else {
                return false;
            };
            let out_ty = from.outputs().into_iter().find(|p| p.name == e.from_port);
            let in_ty = to.inputs().into_iter().find(|p| p.name == e.to_port);
            match (out_ty, in_ty) {
                (Some(o), Some(i)) => o.ty.compatible_with(&i.ty),
                _ => false,
            }
        };
        self.edges.retain(|e| {
            let touches = e.from_node == id.0 || e.to_node == id.0;
            if touches && !port_ok(e) {
                removed.push((
                    NodeId(e.from_node),
                    e.from_port.to_string(),
                    NodeId(e.to_node),
                    e.to_port.to_string(),
                ));
                false
            } else {
                true
            }
        });
        removed
    }

    /// Remove one specific edge, if present. Returns whether it existed. (Editor undo/redo needs
    /// edge-precise removal — `disconnect_input` would take out replacement feeders too.)
    pub fn remove_edge(
        &mut self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> bool {
        let before = self.edges.len();
        self.edges.retain(|e| {
            !(e.from_node == from.0
                && e.from_port == from_port
                && e.to_node == to.0
                && e.to_port == to_port)
        });
        before != self.edges.len()
    }

    /// Whether a specific edge exists.
    pub fn has_edge(&self, from: NodeId, from_port: &str, to: NodeId, to_port: &str) -> bool {
        self.edges.iter().any(|e| {
            e.from_node == from.0
                && e.from_port == from_port
                && e.to_node == to.0
                && e.to_port == to_port
        })
    }

    /// Remove every edge feeding the input `(to, to_port)`; returns how many were removed. Safe
    /// w.r.t. `NodeId` indices — only edges are dropped, nodes are untouched (unlike node removal,
    /// which would renumber). Used by the editor to disconnect / replace a wire.
    pub fn disconnect_input(&mut self, to: NodeId, to_port: &str) -> usize {
        let before = self.edges.len();
        self.edges
            .retain(|e| !(e.to_node == to.0 && e.to_port == to_port));
        before - self.edges.len()
    }

    /// Create a first-class **feedback pair** (z⁻¹): a reader node (source, port `value`) that
    /// emits last tick's value, and a writer node (sink, port `value`) that captures this tick's.
    /// Unlike raw portals, these pairs are recorded — introspectable ([`feedbacks`](Graph::feedbacks))
    /// and serialized through `GraphSpec` (when the element type has registered serde).
    pub fn add_feedback(&mut self, elem: TypeSpec, initial: Value) -> (NodeId, NodeId) {
        self.add_feedback_n(elem, initial, 1)
    }

    /// Like [`add_feedback`] but with a z⁻ⁿ delay (`depth` ticks; clamped to ≥ 1).
    pub fn add_feedback_n(
        &mut self,
        elem: TypeSpec,
        initial: Value,
        depth: usize,
    ) -> (NodeId, NodeId) {
        let portal = Portal::with_depth(elem.clone(), initial.clone(), depth);
        self.portals.push(portal.clone());
        let reader = self.add(portal.reader("value"));
        let writer = self.add(portal.writer("value"));
        self.feedback_recs.push(FeedbackRec {
            reader: reader.0,
            writer: writer.0,
            ty: elem,
            initial,
            portal,
        });
        (reader, writer)
    }

    /// Rebuild a feedback pair **into existing (tombstoned) slots** — the editor's redo path.
    pub fn restore_feedback(
        &mut self,
        reader: NodeId,
        writer: NodeId,
        elem: TypeSpec,
        initial: Value,
        depth: usize,
    ) {
        if reader.0 >= self.nodes.len() || writer.0 >= self.nodes.len() {
            return;
        }
        let portal = Portal::with_depth(elem.clone(), initial.clone(), depth);
        self.portals.push(portal.clone());
        self.replace_node(reader, Box::new(portal.reader("value")));
        self.replace_node(writer, Box::new(portal.writer("value")));
        self.feedback_recs.push(FeedbackRec {
            reader: reader.0,
            writer: writer.0,
            ty: elem,
            initial,
            portal,
        });
    }

    /// Remove the feedback pair containing `node` (either end): tombstones both nodes, drops the
    /// pair's record and its portal. Returns the removed `(reader, writer)`, if any.
    pub fn remove_feedback(&mut self, node: NodeId) -> Option<(NodeId, NodeId)> {
        let idx = self
            .feedback_recs
            .iter()
            .position(|r| r.reader == node.0 || r.writer == node.0)?;
        let rec = self.feedback_recs.remove(idx);
        self.portals.retain(|p| !p.same_slots(&rec.portal));
        self.remove_node(NodeId(rec.reader));
        self.remove_node(NodeId(rec.writer));
        Some((NodeId(rec.reader), NodeId(rec.writer)))
    }

    /// The z⁻ⁿ delay depth of the feedback pair containing `node`, if any.
    pub fn feedback_depth(&self, node: NodeId) -> Option<usize> {
        self.feedback_recs
            .iter()
            .find(|r| r.reader == node.0 || r.writer == node.0)
            .map(|r| r.portal.depth())
    }

    /// The feedback pair containing `node` (either end), if any.
    pub fn feedback_of(&self, node: NodeId) -> Option<(NodeId, NodeId)> {
        self.feedback_recs
            .iter()
            .find(|r| r.reader == node.0 || r.writer == node.0)
            .map(|r| (NodeId(r.reader), NodeId(r.writer)))
    }

    /// Full details of the feedback pair containing `node`: `(reader, writer, type, initial)`.
    pub fn feedback_details(&self, node: NodeId) -> Option<(NodeId, NodeId, &TypeSpec, &Value)> {
        self.feedback_recs
            .iter()
            .find(|r| r.reader == node.0 || r.writer == node.0)
            .map(|r| (NodeId(r.reader), NodeId(r.writer), &r.ty, &r.initial))
    }

    /// Iterate every first-class feedback pair as `(reader, writer, element type)`.
    pub fn feedbacks(&self) -> impl Iterator<Item = (NodeId, NodeId, &TypeSpec)> + '_ {
        self.feedback_recs
            .iter()
            .map(|r| (NodeId(r.reader), NodeId(r.writer), &r.ty))
    }

    /// Feedback pairs in serializable form (reader/writer node indices + element + initial), for
    /// capturing a group/loop BODY that contains portals. Mirrors `to_spec`'s portal capture;
    /// pairs whose element type has no serializer are skipped.
    pub fn feedback_specs(&self) -> Vec<crate::serial::PortalSpec> {
        self.feedback_recs
            .iter()
            .filter_map(|r| {
                let initial = self.registry.serializer(r.ty.id)?(&r.initial)?;
                Some(crate::serial::PortalSpec {
                    reader: r.reader,
                    writer: r.writer,
                    elem: r.ty.id.to_string(),
                    initial,
                    depth: r.portal.depth(),
                })
            })
            .collect()
    }

    /// Set a per-instance value for an (unconnected) input port — the editor's "type into the
    /// socket". Read every tick before the port-spec default; also satisfies compile-time
    /// required-input validation. Wired edges still take precedence.
    pub fn set_input_default(
        &mut self,
        node: NodeId,
        port: &str,
        value: Value,
    ) -> Result<(), ConnectError> {
        let spec = self
            .nodes
            .get(node.0)
            .ok_or_else(|| ConnectError::NoSuchInput {
                node,
                port: port.to_string(),
            })?
            .inputs()
            .into_iter()
            .find(|p| p.name == port)
            .ok_or_else(|| ConnectError::NoSuchInput {
                node,
                port: port.to_string(),
            })?;
        self.input_defaults.insert((node.0, spec.name), value);
        Ok(())
    }

    /// Remove a per-instance input value (falling back to the port-spec default, if any).
    pub fn clear_input_default(&mut self, node: NodeId, port: &str) {
        self.input_defaults
            .retain(|(n, p), _| !(*n == node.0 && *p == port));
    }

    /// The per-instance value set on an input port, if any.
    pub fn input_default(&self, node: NodeId, port: &str) -> Option<&Value> {
        self.input_defaults
            .iter()
            .find(|((n, p), _)| *n == node.0 && *p == port)
            .map(|(_, v)| v)
    }

    // --- read-only introspection (for tooling outside the crate, e.g. the GUI) ---

    /// The graph's type registry (read-only) — e.g. for an editor's element-type dropdown.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// Number of node instances in the (flattened) graph.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Iterate every node instance with its id, in insertion (`NodeId`) order.
    pub fn nodes(&self) -> impl Iterator<Item = (NodeId, &dyn Node)> + '_ {
        self.nodes
            .iter()
            .enumerate()
            .map(|(i, n)| (NodeId(i), n.as_ref()))
    }

    /// Borrow a single node by id, if it exists.
    pub fn node(&self, id: NodeId) -> Option<&dyn Node> {
        self.nodes.get(id.0).map(|n| n.as_ref())
    }

    /// Iterate every connection as a read-only [`EdgeView`].
    pub fn edges(&self) -> impl Iterator<Item = EdgeView> + '_ {
        self.edges.iter().map(|e| EdgeView {
            from: NodeId(e.from_node),
            from_port: e.from_port,
            to: NodeId(e.to_node),
            to_port: e.to_port,
        })
    }
}

/// Validate a connection against the registry + node port specs, returning the edge (or a
/// diagnostic). Shared by `Graph::connect` and group flattening so the rules live in one place.
pub(crate) fn make_edge(
    registry: &Registry,
    nodes: &[Box<dyn Node>],
    from: NodeId,
    from_port: &str,
    to: NodeId,
    to_port: &str,
) -> Result<Edge, ConnectError> {
    let out = nodes[from.0]
        .outputs()
        .into_iter()
        .find(|p| p.name == from_port)
        .ok_or(ConnectError::NoSuchOutput {
            node: from,
            port: from_port.to_string(),
        })?;
    let inp = nodes[to.0]
        .inputs()
        .into_iter()
        .find(|p| p.name == to_port)
        .ok_or(ConnectError::NoSuchInput {
            node: to,
            port: to_port.to_string(),
        })?;

    if !registry.is_registered(out.ty.id) {
        return Err(ConnectError::UnregisteredType { id: out.ty.id });
    }
    if !registry.is_registered(inp.ty.id) {
        return Err(ConnectError::UnregisteredType { id: inp.ty.id });
    }
    if !out.ty.compatible_with(&inp.ty) {
        return Err(ConnectError::TypeMismatch {
            from_node: from,
            from: out.ty,
            to_node: to,
            to: inp.ty,
        });
    }

    // Store the nodes' own `'static` port names (the caller's `&str` may be borrowed/deserialized).
    Ok(Edge {
        from_node: from.0,
        from_port: out.name,
        to_node: to.0,
        to_port: inp.name,
    })
}
