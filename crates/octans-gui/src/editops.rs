//! Selection-level editor operations, Blender-style: make-links (F), copy/paste (Ctrl+C/V),
//! duplicate-with-wiring (Shift+D over a selection), and frame-selected (Ctrl+J). All are
//! undoable (single edits or a `Compound`), all operate on `sel_set` (∪ the active `selected`).

use crate::history::{EdgeRec, EditAction};
use crate::OctansApp;
use octans_core::NodeId;

impl OctansApp {
    /// The current selection as node ids (the active node + the multi-select set), live only.
    pub(crate) fn selection_ids(&self) -> Vec<usize> {
        let mut ids: Vec<usize> = self.sel_set.iter().copied().collect();
        if let Some(s) = self.selected {
            if !ids.contains(&s.0) {
                ids.push(s.0);
            }
        }
        ids.retain(|&i| {
            self.graph
                .node(NodeId(i))
                .map(|n| n.node_type() != octans_core::TOMBSTONE_TYPE)
                .unwrap_or(false)
        });
        ids
    }

    /// Blender's F: wire the selected nodes left→right by position, each adjacent pair connected
    /// on the first type-compatible (output, free input) it finds. One `Compound` undo.
    pub(crate) fn make_links_selected(&mut self) {
        let mut ids = self.selection_ids();
        if ids.len() < 2 {
            self.edit_error = Some("select 2+ nodes to connect (F)".into());
            return;
        }
        // left→right by x (fall back to id)
        ids.sort_by(|&a, &b| {
            let ax = self.layout.rects.get(a).map(|r| r.min.x).unwrap_or(0.0);
            let bx = self.layout.rects.get(b).map(|r| r.min.x).unwrap_or(0.0);
            ax.partial_cmp(&bx)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(&b))
        });
        let mut made = 0;
        for pair in ids.windows(2) {
            let (a, b) = (NodeId(pair[0]), NodeId(pair[1]));
            let outs = self.graph.node(a).map(|n| n.outputs()).unwrap_or_default();
            let ins = self.graph.node(b).map(|n| n.inputs()).unwrap_or_default();
            'pair: for o in &outs {
                for i in &ins {
                    // skip inputs already wired
                    if self.graph.edges().any(|e| e.to == b && e.to_port == i.name) {
                        continue;
                    }
                    if self.graph.can_connect(a, o.name, b, i.name).is_ok() {
                        let (op, ip) = (o.name.to_string(), i.name.to_string());
                        if self.try_connect(a, &op, b, &ip) {
                            made += 1;
                            break 'pair;
                        }
                    }
                }
            }
        }
        if made == 0 {
            self.edit_error = Some("no type-compatible ports among the selection".into());
        }
    }

    /// Copy the selected subgraph (nodes + internal edges) to the clipboard.
    pub(crate) fn copy_selection(&mut self) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            return;
        }
        match self.selection_spec(&ids) {
            Some(spec) => {
                let n = spec.nodes.len();
                self.clipboard = Some(spec);
                self.io_status = Some(format!("copied {n} node(s)"));
            }
            None => {
                self.edit_error = Some("selection can't be copied (a node has no factory)".into())
            }
        }
    }

    /// Paste the clipboard's subgraph at the last cursor position, wiring its internal edges,
    /// selecting the new nodes. One `Compound` undo (AddNode ×N + Connect ×M).
    pub(crate) fn paste_clipboard(&mut self) {
        let Some(spec) = self.clipboard.clone() else {
            self.edit_error = Some("clipboard is empty".into());
            return;
        };
        // Build the nodes first (so we know their new ids), then the edges.
        let mut local_to_new: Vec<usize> = Vec::with_capacity(spec.nodes.len());
        let mut actions: Vec<EditAction> = Vec::new();
        let base = self.last_cursor_world;
        // rough grid so pasted nodes don't stack exactly on the originals
        for (i, ns) in spec.nodes.iter().enumerate() {
            let Some(node) = self.node_registry.build(&ns.type_id, &ns.config) else {
                self.edit_error = Some(format!("can't paste `{}` (no factory)", ns.type_id));
                return;
            };
            let id = self.graph.add_boxed(node);
            local_to_new.push(id.0);
            self.manual_pos.insert(
                id.0,
                base + eframe::egui::vec2(
                    (i as f32 % 3.0) * 190.0,
                    (i as f32 / 3.0).floor() * 90.0,
                ),
            );
            actions.push(EditAction::AddNode {
                id: id.0,
                type_id: ns.type_id.clone(),
                config: ns.config.clone(),
            });
        }
        // socket defaults on pasted nodes
        for d in &spec.defaults {
            if let Some(&nid) = local_to_new.get(d.node) {
                if let Some(de) = self
                    .graph
                    .node(NodeId(nid))
                    .and_then(|n| n.inputs().into_iter().find(|p| p.name == d.port))
                    .and_then(|p| self.graph.registry().deserializer(p.ty.id))
                {
                    if let Some(v) = de(&d.value) {
                        let _ = self.graph.set_input_default(NodeId(nid), &d.port, v);
                    }
                }
            }
        }
        // internal edges, remapped to the new ids
        let mut edge_recs: Vec<EdgeRec> = Vec::new();
        for e in &spec.edges {
            if let (Some(&f), Some(&t)) = (local_to_new.get(e.from), local_to_new.get(e.to)) {
                if self
                    .graph
                    .connect(NodeId(f), &e.from_port, NodeId(t), &e.to_port)
                    .is_ok()
                {
                    edge_recs.push((f, e.from_port.clone(), t, e.to_port.clone()));
                }
            }
        }
        // Record: AddNodes then a single AddMany-less Compound. We reuse Connect actions so undo
        // removes edges before tombstoning nodes.
        for (f, fp, t, tp) in edge_recs {
            actions.push(EditAction::Connect {
                from: f,
                from_port: fp,
                to: t,
                to_port: tp,
                replaced: Vec::new(),
            });
        }
        self.sel_set = local_to_new.iter().copied().collect();
        self.selected = local_to_new.first().map(|&i| NodeId(i));
        self.push_edit(EditAction::Compound(actions));
        self.rebuild_after_edit();
        self.io_status = Some(format!("pasted {} node(s)", local_to_new.len()));
    }

    /// Duplicate the whole selection preserving internal wiring (Shift+D over 2+ nodes). Falls
    /// back to single-node duplicate for one node. Selects the copies.
    pub(crate) fn duplicate_selection(&mut self) {
        let ids = self.selection_ids();
        if ids.len() <= 1 {
            if let Some(sel) = self.selected {
                self.duplicate_node(sel);
            }
            return;
        }
        if let Some(spec) = self.selection_spec(&ids) {
            // paste it offset from the originals
            let anchor = ids
                .iter()
                .filter_map(|&i| self.layout.rects.get(i).map(|r| r.min))
                .fold(None, |acc: Option<eframe::egui::Pos2>, p| {
                    Some(acc.map_or(p, |a| a.min(p)))
                })
                .unwrap_or(self.last_cursor_world);
            self.last_cursor_world = anchor + eframe::egui::vec2(40.0, 40.0);
            self.clipboard = Some(spec);
            self.paste_clipboard();
        }
    }

    /// Frame the current selection into a labeled box (Ctrl+J). Frames are annotation-only.
    pub(crate) fn frame_selected(&mut self) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            self.edit_error = Some("select nodes to frame (Ctrl+J)".into());
            return;
        }
        self.frame_counter += 1;
        let name = format!("frame{}", self.frame_counter);
        self.group_frames.push((name.clone(), ids));
        self.io_status = Some(format!("framed as `{name}`"));
    }
}

#[cfg(test)]
mod tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    /// F wires the selection left→right: with camera(0) and a fresh threshold selected, F
    /// connects cam.frame → threshold.image.
    #[test]
    fn make_links_connects_selected_left_to_right() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        // put the threshold to the right of the camera
        app.manual_pos.insert(cam.0, eframe::egui::pos2(0.0, 0.0));
        app.manual_pos.insert(thr.0, eframe::egui::pos2(300.0, 0.0));
        app.relayout();
        app.sel_set.insert(cam.0);
        app.sel_set.insert(thr.0);
        app.make_links_selected();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "{:?}",
            app.edit_error
        );
    }

    /// Copy a two-node wired selection and paste it: node count grows by 2 and the internal edge
    /// is reproduced; one undo removes the whole paste.
    #[test]
    fn copy_paste_reproduces_internal_edges_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // cam(0) → threshold(1) is an internal edge of the {0,1} selection
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.copy_selection();
        assert!(app.clipboard.is_some());
        let before = app.graph.node_count();
        app.paste_clipboard();
        assert_eq!(app.graph.node_count(), before + 2, "two nodes pasted");
        // the pasted pair keeps cam→threshold wiring
        let new_ids: Vec<usize> = (before..before + 2).collect();
        let internal = app
            .graph
            .edges()
            .any(|e| new_ids.contains(&e.from.0) && new_ids.contains(&e.to.0));
        assert!(internal, "internal edge reproduced among pasted nodes");
        app.undo();
        for i in new_ids {
            assert_eq!(
                app.graph.node(NodeId(i)).unwrap().node_type(),
                octans_core::TOMBSTONE_TYPE,
                "paste undone in one step"
            );
        }
    }

    #[test]
    fn frame_selected_adds_a_frame() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let n = app.group_frames.len();
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.frame_selected();
        assert_eq!(app.group_frames.len(), n + 1);
        assert_eq!(app.group_frames.last().unwrap().1.len(), 2);
    }
}
