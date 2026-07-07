//! Undo/redo — a command stack of invertible edits.
//!
//! `Graph` can't be cloned (boxed nodes) and `GraphSpec` doesn't cover closure-carrying nodes, so
//! snapshots are out. Instead every edit records enough to invert itself, and because deletion
//! tombstones (slots are never reused), undo/redo can restore a node *into its original `NodeId`*
//! via `replace_node` — edges and ids stay consistent by construction.

use crate::OctansApp;
use eframe::egui;
use octans_core::{Node, NodeId};
use serde_json::Value;

/// `(from, from_port, to, to_port)` — an edge as owned data.
pub(crate) type EdgeRec = (usize, String, usize, String);

/// One invertible edit. Stored on the undo stack; `apply_edit(_, true)` re-does it,
/// `apply_edit(_, false)` un-does it.
pub enum EditAction {
    /// A node appended from the palette (undo tombstones the slot; redo rebuilds into it).
    AddNode {
        id: usize,
        type_id: String,
        config: Value,
    },
    /// A node removed (undo rebuilds it in place and restores its edges + position).
    DeleteNode {
        id: usize,
        type_id: String,
        config: Value,
        edges: Vec<EdgeRec>,
        pos: Option<(f32, f32)>,
    },
    /// A wire created into `(to, to_port)`, possibly replacing previous feeders.
    Connect {
        from: usize,
        from_port: String,
        to: usize,
        to_port: String,
        replaced: Vec<(usize, String)>,
    },
    /// The feeders of `(to, to_port)` removed.
    Disconnect {
        to: usize,
        to_port: String,
        removed: Vec<(usize, String)>,
    },
    /// A node's config changed (consecutive edits to the same node coalesce).
    ParamEdit {
        id: usize,
        type_id: String,
        before: Value,
        after: Value,
        /// Edges pruned because the rebuilt node's ports changed (restored on undo).
        dropped_edges: Vec<EdgeRec>,
    },
    /// A node dragged to a new position (`before: None` = it was auto-laid).
    MoveNode {
        id: usize,
        before: Option<(f32, f32)>,
        after: (f32, f32),
    },
    /// A group-template instantiation: several nodes + internal edges appended at once. Undo
    /// tombstones them all; redo rebuilds each into its original slot and reconnects.
    AddMany {
        nodes: Vec<(usize, String, Value)>,
        edges: Vec<EdgeRec>,
        /// The visible group frame created with the instantiation (if any).
        frame: Option<(String, Vec<usize>)>,
    },
    /// An unconnected input port's per-instance value changed ("typed into the socket").
    /// `None` = no per-instance value (falls back to the port-spec default). Coalesces like
    /// ParamEdit. Values are stored as JSON via the type registry's (de)serializers.
    SocketEdit {
        node: usize,
        port: String,
        before: Option<Value>,
        after: Option<Value>,
    },
    /// A feedback pair created (`added: true`) or deleted (`added: false`). Undo inverts.
    Feedback {
        reader: usize,
        writer: usize,
        elem: String,
        initial: Value,
        added: bool,
    },
    /// A placed composite's editor parameters changed (loop count, branch list). The node is
    /// rebuilt from `after`/`before` on redo/undo; pruned edges are restored on undo.
    CompositeEdit {
        id: usize,
        before: crate::CompositeInfo,
        after: crate::CompositeInfo,
        dropped_edges: Vec<EdgeRec>,
    },
    /// A feedback pair's element type / initial value changed (rebuilt in its slots).
    FeedbackEdit {
        reader: usize,
        writer: usize,
        elem_before: String,
        elem_after: String,
        initial_before: Value,
        initial_after: Value,
        depth_before: usize,
        depth_after: usize,
        dropped_edges: Vec<EdgeRec>,
    },
    /// A template's body changed (a node inside a composite container was edited, or a zone was
    /// ♻ synced). `before: None` = the template didn't exist yet.
    TemplateEdit {
        name: String,
        before: Option<octans_core::BodySpec>,
        after: Option<octans_core::BodySpec>,
    },
    /// A Map/Loop/Strategy placed over named template(s). Redo rebuilds it from the templates'
    /// BodySpecs (kept in the app's template list), so the closure-carrying node is reproducible.
    AddComposite {
        id: usize,
        kind: String,
        template: String,
        count: usize,
        template_b: Option<String>,
    },
    /// A node's muted (bypass) state toggled. Live — no recompile.
    SetMuted { id: usize, muted: bool },
    /// Several edits applied as ONE undo step (e.g. absorbing a canvas node into a container:
    /// the template grows AND the outer node is removed together). Forward applies in order;
    /// undo reverses in reverse order.
    Compound(Vec<EditAction>),
    /// A template's boundary INTERFACE changed (ports added/removed/renamed). Like `TemplateEdit`
    /// it swaps the spec + rebuilds composites, but it also migrates the graph edges of every
    /// composite using the template across the renames (a renamed boundary renames the
    /// composite's port, which would otherwise orphan its wires). `renames` is
    /// `(is_input, old_name, new_name)`.
    InterfaceEdit {
        name: String,
        before: octans_core::BodySpec,
        after: octans_core::BodySpec,
        renames: Vec<(bool, String, String)>,
        /// Parent-graph edges dropped because a boundary port was RETYPED or REMOVED (a rename is
        /// migrated, not dropped). Undo restores them (the before-spec makes them fit again); redo
        /// re-prunes. `(from, from_port, to, to_port)` on each composite using the template.
        dropped_edges: Vec<EdgeRec>,
    },
    /// A composite (loop/switch/strategy/group/map) node was deleted. Forward tombstones it and
    /// drops its `composite_branches`/`strategies` bookkeeping; undo rebuilds it from `info`
    /// (composites carry no serde config, so a plain `DeleteNode` couldn't restore them) and
    /// reconnects its edges.
    DeleteComposite {
        id: usize,
        info: crate::CompositeInfo,
        edges: Vec<EdgeRec>,
        pos: Option<(f32, f32)>,
    },
    /// An annotation frame (Ctrl+J) created around a set of members. Forward adds it to
    /// `group_frames`; undo removes it. Frames are view-only (no engine effect).
    AddFrame { name: String, members: Vec<usize> },
    /// A composite added carrying its FULL `CompositeInfo` (unlike `AddComposite`, which only
    /// stores two branches and so can't represent an N-case switch/strategy or its labels). Used
    /// by composite duplication. Forward rebuilds it into its slot; undo tombstones it.
    AddCompositeFull {
        id: usize,
        info: crate::CompositeInfo,
    },
    /// A template (a composite's backing body) was renamed GLOBALLY: the `templates` entry, the
    /// `private_bodies` set, every `composite_branches` reference (+ its tab label), and every
    /// nested `{branches:[…]}` in other templates' body specs all move `old`→`new`, then the
    /// affected composites rebuild. Undo swaps the names back. This is what makes a case tab's
    /// rename the composite's real name everywhere (a body is used once, in its own context).
    RenameTemplate { old: String, new: String },
}

impl OctansApp {
    /// Rebuild a node instance for undo/redo: prefer the serde factory (exact config), fall back
    /// to the catalog constructor (default config — best effort for non-serde types; a port
    /// mismatch surfaces as unrestored edges + a compile error, never corruption).
    pub(crate) fn rebuild_node(&self, type_id: &str, config: &Value) -> Option<Box<dyn Node>> {
        if !config.is_null() {
            if let Some(n) = self.node_registry.build(type_id, config) {
                return Some(n);
            }
        }
        self.catalog.make(type_id)
    }

    /// Record a fresh edit: pushes onto the undo stack and invalidates the redo stack. While a
    /// [`batched`](Self::batched) block is open, the edit is buffered into it instead (so the whole
    /// block collapses to one `Compound` undo).
    pub(crate) fn push_edit(&mut self, a: EditAction) {
        if let Some(batch) = self.edit_batch.as_mut() {
            batch.push(a);
            return;
        }
        self.undo_stack.push(a);
        if self.undo_stack.len() > 200 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    /// Run `f`, coalescing every edit it records into a single `Compound` undo step. Nesting is
    /// supported (an inner batch flattens into the outer one). A no-op batch records nothing.
    pub(crate) fn batched(&mut self, f: impl FnOnce(&mut Self)) {
        let outer = self.edit_batch.take();
        self.edit_batch = Some(Vec::new());
        f(self);
        let batch = self.edit_batch.take().unwrap_or_default();
        self.edit_batch = outer;
        match batch.len() {
            0 => {}
            1 => self.push_edit(batch.into_iter().next().unwrap()),
            _ => self.push_edit(EditAction::Compound(batch)),
        }
    }

    pub fn undo(&mut self) {
        if let Some(a) = self.undo_stack.pop() {
            self.apply_edit(&a, false);
            self.redo_stack.push(a);
        }
    }

    pub fn redo(&mut self) {
        if let Some(a) = self.redo_stack.pop() {
            self.apply_edit(&a, true);
            self.undo_stack.push(a);
        }
    }

    /// Apply an edit forward/backward without recording it (Compound sub-application uses this).
    pub(crate) fn apply_edit_public(&mut self, a: &EditAction, forward: bool) {
        self.apply_edit(a, forward);
    }

    fn apply_edit(&mut self, a: &EditAction, forward: bool) {
        match a {
            EditAction::SetMuted { id, muted } => {
                self.graph
                    .set_muted(NodeId(*id), if forward { *muted } else { !*muted });
                if self.compile_error.is_some() {
                    self.recompile();
                }
            }
            EditAction::Compound(actions) => {
                if forward {
                    for sub in actions {
                        self.apply_edit(sub, true);
                    }
                } else {
                    for sub in actions.iter().rev() {
                        self.apply_edit(sub, false);
                    }
                }
            }
            EditAction::AddNode {
                id,
                type_id,
                config,
            } => {
                if forward {
                    if let Some(node) = self.rebuild_node(type_id, config) {
                        self.graph.replace_node(NodeId(*id), node);
                    }
                } else {
                    self.graph.remove_node(NodeId(*id));
                    self.manual_pos.remove(id);
                }
            }
            EditAction::DeleteNode {
                id,
                type_id,
                config,
                edges,
                pos,
            } => {
                if forward {
                    self.graph.remove_node(NodeId(*id));
                    self.manual_pos.remove(id);
                } else if let Some(node) = self.rebuild_node(type_id, config) {
                    self.graph.replace_node(NodeId(*id), node);
                    for (f, fp, t, tp) in edges {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                    }
                    if let Some((x, y)) = pos {
                        self.manual_pos.insert(*id, egui::pos2(*x, *y));
                    }
                }
            }
            EditAction::Connect {
                from,
                from_port,
                to,
                to_port,
                replaced,
            } => {
                self.graph.disconnect_input(NodeId(*to), to_port);
                if forward {
                    let _ = self
                        .graph
                        .connect(NodeId(*from), from_port, NodeId(*to), to_port);
                } else {
                    for (f, fp) in replaced {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*to), to_port);
                    }
                }
            }
            EditAction::Disconnect {
                to,
                to_port,
                removed,
            } => {
                if forward {
                    self.graph.disconnect_input(NodeId(*to), to_port);
                } else {
                    for (f, fp) in removed {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*to), to_port);
                    }
                }
            }
            EditAction::ParamEdit {
                id,
                type_id,
                before,
                after,
                dropped_edges,
            } => {
                let cfg = if forward { after } else { before };
                if let Some(node) = self.node_registry.build(type_id, cfg) {
                    self.graph.replace_node(NodeId(*id), node);
                    if forward {
                        // Restore the recorded post-state exactly: prune what no longer fits AND
                        // remove every edge that was dropped mid-session (a coalesced edit run
                        // may have pruned a wire whose port exists again in the final config).
                        let _ = self.graph.prune_orphan_edges(NodeId(*id));
                        for (f, fp, t, tp) in dropped_edges {
                            self.graph.remove_edge(NodeId(*f), fp, NodeId(*t), tp);
                        }
                    } else {
                        for (f, fp, t, tp) in dropped_edges {
                            if !self.graph.has_edge(NodeId(*f), fp, NodeId(*t), tp) {
                                let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                            }
                        }
                    }
                }
            }
            EditAction::MoveNode { id, before, after } => {
                if forward {
                    self.manual_pos.insert(*id, egui::pos2(after.0, after.1));
                } else {
                    match before {
                        Some((x, y)) => {
                            self.manual_pos.insert(*id, egui::pos2(*x, *y));
                        }
                        None => {
                            self.manual_pos.remove(id);
                        }
                    }
                }
            }
            EditAction::SocketEdit {
                node,
                port,
                before,
                after,
            } => {
                let json = if forward { after } else { before };
                self.set_socket_from_json(NodeId(*node), port, json.as_ref());
            }
            EditAction::AddMany {
                nodes,
                edges,
                frame,
            } => {
                if forward {
                    if let Some(f) = frame {
                        if !self.group_frames.contains(f) {
                            self.group_frames.push(f.clone());
                        }
                    }
                    for (id, type_id, config) in nodes {
                        if let Some(node) = self.rebuild_node(type_id, config) {
                            self.graph.replace_node(NodeId(*id), node);
                        }
                    }
                    for (f, fp, t, tp) in edges {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                    }
                } else {
                    for (id, _, _) in nodes {
                        self.graph.remove_node(NodeId(*id));
                        self.manual_pos.remove(id);
                    }
                    if let Some(f) = frame {
                        self.group_frames.retain(|g| g != f);
                    }
                }
            }
            EditAction::Feedback {
                reader,
                writer,
                elem,
                initial,
                added,
            } => {
                let make = *added == forward;
                if make {
                    let elem_static: &'static str = Box::leak(elem.clone().into_boxed_str());
                    let ty = octans_core::TypeSpec::scalar(elem_static);
                    if let Some(v) = self
                        .graph
                        .registry()
                        .deserializer(elem_static)
                        .and_then(|de| de(initial))
                    {
                        // Feedback created via the palette is z⁻¹; z⁻ⁿ depth changes go through
                        // FeedbackEdit, not this add/remove action.
                        self.graph
                            .restore_feedback(NodeId(*reader), NodeId(*writer), ty, v, 1);
                    }
                } else {
                    self.graph.remove_feedback(NodeId(*reader));
                }
            }
            EditAction::CompositeEdit {
                id,
                before,
                after,
                dropped_edges,
            } => {
                let info = if forward { after } else { before };
                let _ = self.rebuild_composite_node(*id, &info.clone());
                if !forward {
                    for (f, fp, t, tp) in dropped_edges {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                    }
                }
            }
            EditAction::FeedbackEdit {
                reader,
                writer,
                elem_before,
                elem_after,
                initial_before,
                initial_after,
                depth_before,
                depth_after,
                dropped_edges,
            } => {
                let (elem, initial_json, depth) = if forward {
                    (elem_after, initial_after, *depth_after)
                } else {
                    (elem_before, initial_before, *depth_before)
                };
                let init = (!initial_json.is_null()).then_some(initial_json.clone());
                if let Some((elem_static, val)) = self.feedback_value(elem, init.as_ref()) {
                    let _ = self.swap_feedback(
                        NodeId(*reader),
                        NodeId(*writer),
                        elem_static,
                        val,
                        depth,
                    );
                    if !forward {
                        for (f, fp, t, tp) in dropped_edges {
                            let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                        }
                    }
                }
            }
            EditAction::TemplateEdit {
                name,
                before,
                after,
            } => {
                let spec = if forward { after } else { before };
                match spec {
                    Some(sp) => {
                        if let Some(slot) = self.templates.iter_mut().find(|(n, _)| n == name) {
                            slot.1 = sp.clone();
                        } else {
                            self.templates.push((name.clone(), sp.clone()));
                        }
                    }
                    None => self.templates.retain(|(n, _)| n != name),
                }
                self.rebuild_composites_using(&name.clone());
            }
            EditAction::AddComposite {
                id,
                kind,
                template,
                count,
                template_b,
            } => {
                if forward {
                    if kind == "strategy" {
                        if let Some(tb) = template_b {
                            if let Some((node, handle)) = self.build_strategy(template, tb) {
                                self.graph.replace_node(NodeId(*id), node);
                                self.strategies.retain(|(n, _)| n.0 != *id);
                                self.strategies.push((NodeId(*id), handle));
                            }
                        }
                    } else if kind == "branch_switch" {
                        if let Some(tb) = template_b {
                            if let Some(node) = self.build_branch_switch(template, tb) {
                                self.graph.replace_node(NodeId(*id), node);
                            }
                        }
                    } else if kind == "bool_switch" {
                        if let Some(tb) = template_b {
                            if let Some(node) =
                                self.build_bool_switch_n(&[template.clone(), tb.clone()])
                            {
                                self.graph.replace_node(NodeId(*id), node);
                            }
                        }
                    } else if let Some(node) = self.build_composite(kind, template, *count) {
                        self.graph.replace_node(NodeId(*id), node);
                    }
                    let mut branches = vec![template.clone()];
                    if let Some(tb) = template_b {
                        branches.push(tb.clone());
                    }
                    self.composite_branches.insert(
                        *id,
                        crate::CompositeInfo {
                            kind: kind.clone(),
                            branches,
                            count: *count,
                            labels: Vec::new(),
                        },
                    );
                } else {
                    self.graph.remove_node(NodeId(*id));
                    self.manual_pos.remove(id);
                    self.strategies.retain(|(n, _)| n.0 != *id);
                    self.composite_branches.remove(id);
                }
            }
            EditAction::InterfaceEdit {
                name,
                before,
                after,
                renames,
                dropped_edges,
            } => {
                let spec = if forward { after } else { before };
                if let Some(slot) = self.templates.iter_mut().find(|(n, _)| n == name) {
                    slot.1 = spec.clone();
                } else {
                    self.templates.push((name.clone(), spec.clone()));
                }
                self.rebuild_composites_using(&name.clone());
                // Migrate the graph edges of every composite using this template across the
                // renames (forward: old→new; undo: new→old).
                let ids: Vec<usize> = self
                    .composite_branches
                    .iter()
                    .filter(|(_, i)| i.branches.iter().any(|b| b == name))
                    .map(|(id, _)| *id)
                    .collect();
                for cid in &ids {
                    for (is_input, old, new) in renames {
                        let (from, to) = if forward { (old, new) } else { (new, old) };
                        self.migrate_composite_edge(*cid, *is_input, from, to);
                    }
                }
                if forward {
                    // Redo: a retyped/removed boundary orphans its wires again — drop them.
                    for cid in &ids {
                        let _ = self.graph.prune_orphan_edges(NodeId(*cid));
                    }
                } else {
                    // Undo: the before-spec makes the retyped/removed ports fit again — restore
                    // the wires that were dropped when the interface changed.
                    for (f, fp, t, tp) in dropped_edges {
                        let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                    }
                }
                self.recompile();
            }
            EditAction::DeleteComposite {
                id,
                info,
                edges,
                pos,
            } => {
                if forward {
                    self.graph.remove_node(NodeId(*id));
                    self.manual_pos.remove(id);
                    self.strategies.retain(|(n, _)| n.0 != *id);
                    self.composite_branches.remove(id);
                } else {
                    // rebuild_composite_node re-inserts composite_branches + (for strategy) the
                    // handle, into the same tombstoned slot.
                    if self.rebuild_composite_node(*id, info).is_some() {
                        for (f, fp, t, tp) in edges {
                            let _ = self.graph.connect(NodeId(*f), fp, NodeId(*t), tp);
                        }
                        if let Some((x, y)) = pos {
                            self.manual_pos.insert(*id, egui::pos2(*x, *y));
                        }
                    }
                }
            }
            EditAction::AddFrame { name, members } => {
                if forward {
                    self.group_frames.push((name.clone(), members.clone()));
                } else {
                    self.group_frames.retain(|(n, _)| n != name);
                }
            }
            EditAction::AddCompositeFull { id, info } => {
                if forward {
                    // rebuild_composite_node re-inserts composite_branches + (strategy) the handle.
                    self.rebuild_composite_node(*id, info);
                } else {
                    self.graph.remove_node(NodeId(*id));
                    self.manual_pos.remove(id);
                    self.strategies.retain(|(n, _)| n.0 != *id);
                    self.composite_branches.remove(id);
                }
            }
            EditAction::RenameTemplate { old, new } => {
                let (from, to) = if forward { (old, new) } else { (new, old) };
                self.rename_template_global(from, to);
            }
        }
        self.rebuild_after_edit();
    }

    /// The JSON form of a port's current per-instance value, via the registry serializer.
    pub(crate) fn socket_json(&self, node: NodeId, port: &str) -> Option<Value> {
        let v = self.graph.input_default(node, port)?;
        let ty = self
            .graph
            .node(node)?
            .inputs()
            .into_iter()
            .find(|p| p.name == port)?
            .ty;
        self.graph.registry().serializer(ty.id)?(v)
    }

    /// Set (or clear) a port's per-instance value from its JSON form.
    pub(crate) fn set_socket_from_json(&mut self, node: NodeId, port: &str, json: Option<&Value>) {
        match json {
            None => self.graph.clear_input_default(node, port),
            Some(j) => {
                let Some(ty) = self
                    .graph
                    .node(node)
                    .and_then(|n| n.inputs().into_iter().find(|p| p.name == port))
                    .map(|p| p.ty)
                else {
                    return;
                };
                if let Some(de) = self.graph.registry().deserializer(ty.id) {
                    if let Some(v) = de(j) {
                        let _ = self.graph.set_input_default(node, port, v);
                    }
                }
            }
        }
    }

    /// Add a node of the given catalog type (the palette's ➕), recording the edit.
    pub fn add_node_from_catalog(&mut self, type_id: &str) -> Option<NodeId> {
        let node = self.catalog.make(type_id)?;
        let config = node.to_json();
        let id = self.graph.add_boxed(node);
        self.push_edit(EditAction::AddNode {
            id: id.0,
            type_id: type_id.to_string(),
            config,
        });
        self.rebuild_after_edit();
        Some(id)
    }

    /// Add a node built from a serde factory with an explicit config (the palette's structural
    /// pickers — e.g. a Gather with a chosen element type and arity), recording the edit.
    pub fn add_node_with_config(
        &mut self,
        type_id: &str,
        config: serde_json::Value,
    ) -> Option<NodeId> {
        let node = self.node_registry.build(type_id, &config)?;
        let id = self.graph.add_boxed(node);
        self.push_edit(EditAction::AddNode {
            id: id.0,
            type_id: type_id.to_string(),
            config,
        });
        self.rebuild_after_edit();
        Some(id)
    }

    /// Add a catalog node with ONE enum field preset (the smart-add "Math (sin)" path). Merges the
    /// override onto the type's FULL default config (from the catalog sample) — never a partial
    /// config, which would panic the serde factory on a missing sibling field.
    pub fn add_node_preset(&mut self, type_id: &str, field: &str, option: &str) -> Option<NodeId> {
        let mut config = self.catalog.make(type_id)?.to_json();
        config
            .as_object_mut()?
            .insert(field.to_string(), Value::String(option.to_string()));
        self.add_node_with_config(type_id, config)
    }

    /// Disconnect every feeder of an input port, recording the edit (the canvas's right-click).
    pub fn disconnect_edit(&mut self, to: NodeId, to_port: &str) {
        let removed: Vec<(usize, String)> = self
            .graph
            .edges()
            .filter(|e| e.to == to && e.to_port == to_port)
            .map(|e| (e.from.0, e.from_port.to_string()))
            .collect();
        if removed.is_empty() {
            return;
        }
        self.graph.disconnect_input(to, to_port);
        self.push_edit(EditAction::Disconnect {
            to: to.0,
            to_port: to_port.to_string(),
            removed,
        });
        self.rebuild_after_edit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneKind;
    use octans_core::{NodeId, TOMBSTONE_TYPE};

    /// After tidy, a structural edit (disconnecting a wire) must NOT re-flow the layout — tidy
    /// pins its result so nodes don't jump when the edge-driven auto-layout would otherwise change.
    #[test]
    fn tidy_pins_positions_against_disconnect() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.tidy_layout();
        let before: Vec<(usize, f32, f32)> = app
            .view
            .nodes
            .iter()
            .filter(|v| !v.dead)
            .map(|v| {
                let m = app.layout.rects[v.id.0].min;
                (v.id.0, m.x, m.y)
            })
            .collect();
        // cam#0 → threshold#1 (port "image"); disconnecting it changes the depth layering.
        app.disconnect_edit(NodeId(1), "image");
        for (id, x, y) in before {
            let m = app.layout.rects[id].min;
            assert!(
                (m.x - x).abs() < 0.01 && (m.y - y).abs() < 0.01,
                "node {id} jumped from ({x},{y}) to ({},{})",
                m.x,
                m.y
            );
        }
    }

    #[test]
    fn add_undo_redo_round_trips() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let n0 = app.graph.node_count();
        let id = app
            .add_node_from_catalog("octans.std.synthetic_camera")
            .unwrap();
        assert_eq!(app.graph.node_count(), n0 + 1);

        app.undo();
        assert_eq!(
            app.graph.node(id).unwrap().node_type(),
            TOMBSTONE_TYPE,
            "undo tombstones the added node"
        );
        app.redo();
        assert_eq!(
            app.graph.node(id).unwrap().node_type(),
            "octans.std.synthetic_camera",
            "redo rebuilds it into the same slot"
        );
    }

    #[test]
    fn connect_and_disconnect_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = app
            .add_node_from_catalog("octans.std.synthetic_camera")
            .unwrap();
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();

        assert!(app.try_connect(cam, "frame", thr, "image"));
        let edges_after = app.graph.edges().count();
        app.undo(); // undo the connect
        assert_eq!(app.graph.edges().count(), edges_after - 1);
        app.redo();
        assert_eq!(app.graph.edges().count(), edges_after);

        app.disconnect_edit(thr, "image");
        assert_eq!(app.graph.edges().count(), edges_after - 1);
        app.undo(); // undo the disconnect → wire restored
        assert_eq!(app.graph.edges().count(), edges_after);
    }

    #[test]
    fn delete_undo_restores_node_and_edges() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let thr = NodeId(1); // camera(0) → threshold(1) → blobcount(2) → …
        assert_eq!(
            app.graph.node(thr).unwrap().node_type(),
            "octans.std.threshold"
        );
        let edges_before = app.graph.edges().count();

        app.delete_node(thr);
        assert_eq!(app.graph.node(thr).unwrap().node_type(), TOMBSTONE_TYPE);
        // blobcount lost its feeder but the graph still compiles — it just skips at runtime (an
        // unconnected required input is a warning, not a fatal error).
        assert!(app.compile_error.is_none(), "graph still compiles");

        app.undo();
        assert_eq!(
            app.graph.node(thr).unwrap().node_type(),
            "octans.std.threshold"
        );
        assert_eq!(app.graph.edges().count(), edges_before, "edges restored");
        assert!(app.compile_error.is_none(), "graph compiles again");
    }

    #[test]
    fn param_edit_undo_restores_config() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let before = app.graph.node(cam).unwrap().to_json();
        let mut after = before.clone();
        after["w"] = serde_json::json!(128);

        let node = app
            .node_registry
            .build("octans.std.synthetic_camera", &after)
            .unwrap();
        app.graph.replace_node(cam, node);
        app.push_edit(EditAction::ParamEdit {
            id: cam.0,
            type_id: "octans.std.synthetic_camera".into(),
            before: before.clone(),
            after,
            dropped_edges: Vec::new(),
        });

        assert_eq!(app.graph.node(cam).unwrap().to_json()["w"], 128);
        app.undo();
        assert_eq!(app.graph.node(cam).unwrap().to_json(), before);
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::scene::SceneKind;

    /// Coalesced ParamEdit session arity 3→2→3 with a wire on in2: does undo/redo round-trip?
    #[test]
    fn coalesced_param_edit_roundtrip() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let g3 = app
            .add_node_with_config(
                "octans.core.gather",
                serde_json::json!({ "elem": "octans.f64", "arity": 3 }),
            )
            .unwrap();
        let a = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        assert!(app.try_connect(a, "value", g3, "in2"));
        let before = app.graph.node(g3).unwrap().to_json();

        // edit 1: arity 3 -> 2 (as the properties panel does)
        let after1 = serde_json::json!({ "elem": "octans.f64", "arity": 2 });
        let node = app
            .node_registry
            .build("octans.core.gather", &after1)
            .unwrap();
        app.graph.replace_node(g3, node);
        let dropped: Vec<EdgeRec> = app
            .graph
            .prune_orphan_edges(g3)
            .into_iter()
            .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
            .collect();
        assert_eq!(dropped.len(), 1);
        app.push_edit(EditAction::ParamEdit {
            id: g3.0,
            type_id: "octans.core.gather".into(),
            before: before.clone(),
            after: after1,
            dropped_edges: dropped,
        });

        // edit 2 (coalesced): arity 2 -> 3
        let after2 = serde_json::json!({ "elem": "octans.f64", "arity": 3 });
        let node = app
            .node_registry
            .build("octans.core.gather", &after2)
            .unwrap();
        app.graph.replace_node(g3, node);
        let dropped2: Vec<EdgeRec> = app
            .graph
            .prune_orphan_edges(g3)
            .into_iter()
            .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
            .collect();
        if let Some(EditAction::ParamEdit {
            after: aa,
            dropped_edges,
            ..
        }) = app.undo_stack.last_mut()
        {
            *aa = after2;
            dropped_edges.extend(dropped2);
            app.redo_stack.clear();
        } else {
            panic!("expected coalesce");
        }

        let in2_edges = |app: &OctansApp| {
            app.graph
                .edges()
                .filter(|e| e.to == g3 && e.to_port == "in2")
                .count()
        };
        // post-session state: arity 3, wire GONE (pruned mid-session)
        assert_eq!(in2_edges(&app), 0, "wire pruned mid-session");

        app.undo();
        assert_eq!(in2_edges(&app), 1, "undo restores original wire");

        app.redo();
        assert_eq!(
            in2_edges(&app),
            0,
            "redo reproduces the post-session state (the mid-session prune included)"
        );
        app.undo();
        assert_eq!(in2_edges(&app), 1, "the round trip is stable");
    }
}
