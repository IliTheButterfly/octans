//! Selection-level editor operations, Blender-style: make-links (F), copy/paste (Ctrl+C/V),
//! duplicate-with-wiring (Shift+D over a selection), and frame-selected (Ctrl+J). All are
//! undoable (single edits or a `Compound`), all operate on `sel_set` (∪ the active `selected`).

use crate::history::{EdgeRec, EditAction};
use crate::{ClipComposite, OctansApp};
use octans_core::NodeId;

/// The clipboard serialized for the OS text clipboard, so a subgraph copied in one Octans window
/// can be pasted into another. Wrapped under a marker key so we ignore unrelated pasted text.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ClipboardDoc {
    pub spec: octans_core::BodySpec,
    #[serde(default)]
    pub layout: Vec<(f32, f32)>,
    #[serde(default)]
    pub composites: Vec<ClipComposite>,
}

impl OctansApp {
    /// The current clipboard as OS-clipboard text (a `{"octans_clip": …}` JSON doc), if non-empty.
    pub(crate) fn clipboard_to_text(&self) -> Option<String> {
        let spec = self.clipboard.clone()?;
        let doc = ClipboardDoc {
            spec,
            layout: self.clipboard_layout.iter().map(|v| (v.x, v.y)).collect(),
            composites: self.clipboard_composites.clone(),
        };
        serde_json::to_string(&serde_json::json!({ "octans_clip": doc })).ok()
    }

    /// If `text` is an Octans clipboard doc, load it into the in-memory clipboard (so a subsequent
    /// `paste_clipboard` places it). Returns whether it was ours — foreign text is ignored.
    pub(crate) fn load_clipboard_from_text(&mut self, text: &str) -> bool {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            return false;
        };
        let Some(inner) = v.get("octans_clip") else {
            return false;
        };
        let Ok(doc) = serde_json::from_value::<ClipboardDoc>(inner.clone()) else {
            return false;
        };
        if doc.spec.nodes.is_empty() {
            return false;
        }
        self.clipboard = Some(doc.spec);
        self.clipboard_layout = doc
            .layout
            .into_iter()
            .map(|(x, y)| eframe::egui::vec2(x, y))
            .collect();
        self.clipboard_composites = doc.composites;
        true
    }
}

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
        // Each successful pair records its own Connect; batch them into ONE undo step (Blender's
        // F is a single operation, so a single Ctrl+Z should undo the whole thing).
        let mut made = 0;
        self.batched(|app| {
            for pair in ids.windows(2) {
                let (a, b) = (NodeId(pair[0]), NodeId(pair[1]));
                let outs = app.graph.node(a).map(|n| n.outputs()).unwrap_or_default();
                let ins = app.graph.node(b).map(|n| n.inputs()).unwrap_or_default();
                'pair: for o in &outs {
                    for i in &ins {
                        // skip inputs already wired
                        if app.graph.edges().any(|e| e.to == b && e.to_port == i.name) {
                            continue;
                        }
                        if app.graph.can_connect(a, o.name, b, i.name).is_ok() {
                            let (op, ip) = (o.name.to_string(), i.name.to_string());
                            if app.try_connect(a, &op, b, &ip) {
                                made += 1;
                                break 'pair;
                            }
                        }
                    }
                }
            }
        });
        if made == 0 {
            self.edit_error = Some("no type-compatible ports among the selection".into());
        }
    }

    /// Delete the whole selection (Blender's X/Delete over multiple nodes) as ONE undo step.
    /// Snapshots the ids first (deletion mutates the graph and can tombstone feedback partners),
    /// then skips anything already gone. Group I/O nodes are refused inside `delete_node`.
    pub(crate) fn delete_selection(&mut self) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            if let Some(sel) = self.selected {
                self.delete_node(sel);
            }
            return;
        }
        self.batched(|app| {
            for id in ids {
                // A feedback partner or an already-deleted node may be gone by now.
                let alive = app
                    .graph
                    .node(NodeId(id))
                    .map(|n| n.node_type() != octans_core::TOMBSTONE_TYPE)
                    .unwrap_or(false);
                if alive {
                    app.delete_node(NodeId(id));
                }
            }
        });
        self.sel_set.clear();
        self.selected = None;
    }

    /// The topmost live node whose box contains this world point (for gesture hit-testing).
    pub(crate) fn node_at_world(&self, w: eframe::egui::Pos2) -> Option<usize> {
        self.view
            .nodes
            .iter()
            .rev()
            .find(|vn| {
                !vn.dead
                    && self
                        .layout
                        .rects
                        .get(vn.id.0)
                        .is_some_and(|r| r.contains(w))
            })
            .map(|vn| vn.id.0)
    }

    /// Wire node `a` to node `b` on their first type-compatible (output, free input) pair. Returns
    /// whether a wire was made. The shared core of F make-links and Alt+RMB lazy-connect.
    pub(crate) fn connect_first_compatible(&mut self, a: NodeId, b: NodeId) -> bool {
        let outs = self.graph.node(a).map(|n| n.outputs()).unwrap_or_default();
        let ins = self.graph.node(b).map(|n| n.inputs()).unwrap_or_default();
        for o in &outs {
            for i in &ins {
                if self.graph.edges().any(|e| e.to == b && e.to_port == i.name) {
                    continue; // input already fed
                }
                if self.graph.can_connect(a, o.name, b, i.name).is_ok() {
                    let (op, ip) = (o.name.to_string(), i.name.to_string());
                    return self.try_connect(a, &op, b, &ip);
                }
            }
        }
        false
    }

    /// Node Wrangler lazy-connect: wire two nodes, trying `a→b` then `b→a` so drag direction
    /// doesn't matter. Records `edit_error` if nothing compatible.
    pub(crate) fn lazy_connect_nodes(&mut self, a: usize, b: usize) {
        if a == b {
            return;
        }
        let (a, b) = (NodeId(a), NodeId(b));
        if !self.connect_first_compatible(a, b) && !self.connect_first_compatible(b, a) {
            self.edit_error = Some("no type-compatible ports between those nodes".into());
        }
    }

    /// Begin a keyboard grab (Blender's G): the current selection starts following the cursor.
    /// No-op with an empty selection. The move is applied/committed per frame in `tick_grab`.
    pub(crate) fn begin_grab(&mut self) {
        let ids = self.selection_ids();
        let members: Vec<crate::GrabMember> = ids
            .iter()
            .filter_map(|&id| {
                let start = self.layout.rects.get(id)?.min;
                Some((id, self.manual_pos.get(&id).map(|p| (p.x, p.y)), start))
            })
            .collect();
        if members.is_empty() {
            return;
        }
        self.move_mode = Some(crate::MoveMode {
            origin: self.last_cursor_world,
            members,
            axis: None,
        });
    }

    /// Blender's Ctrl+X (dissolve): delete each selected node but heal its through-wire — reconnect
    /// its first upstream feeder to every type-compatible downstream consumer before removing it.
    /// One `Compound` undo. Nodes with no bridgeable feeder just get deleted.
    pub(crate) fn dissolve_selection(&mut self) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            if let Some(sel) = self.selected {
                self.delete_node(sel);
            }
            return;
        }
        self.batched(|app| {
            for id in ids {
                let n = NodeId(id);
                let gone = app
                    .graph
                    .node(n)
                    .map(|x| x.node_type() == octans_core::TOMBSTONE_TYPE)
                    .unwrap_or(true);
                if gone {
                    continue;
                }
                // First upstream feeder into this node, then every downstream consumer of it.
                let src = app
                    .graph
                    .edges()
                    .find(|e| e.to == n)
                    .map(|e| (e.from, e.from_port.to_string()));
                if let Some((sf, sp)) = src {
                    let outs: Vec<(NodeId, String)> = app
                        .graph
                        .edges()
                        .filter(|e| e.from == n)
                        .map(|e| (e.to, e.to_port.to_string()))
                        .collect();
                    for (tn, tp) in outs {
                        if app.graph.can_connect(sf, &sp, tn, &tp).is_ok() {
                            app.try_connect(sf, &sp, tn, &tp);
                        }
                    }
                }
                app.delete_node(n);
            }
        });
        self.sel_set.clear();
        self.selected = None;
    }

    /// Blender's L: grow the selection to the whole connected island(s) of the current seeds —
    /// flood-fill across edges in BOTH directions. Seeds are the current selection (or nothing).
    pub(crate) fn select_linked(&mut self) {
        let seeds = self.selection_ids();
        if seeds.is_empty() {
            self.edit_error = Some("select a node first, then L to grow to its island".into());
            return;
        }
        // adjacency both ways
        let mut stack: Vec<usize> = seeds;
        let mut seen: std::collections::HashSet<usize> = stack.iter().copied().collect();
        while let Some(n) = stack.pop() {
            for e in self.graph.edges() {
                let hit = if e.from.0 == n {
                    Some(e.to.0)
                } else if e.to.0 == n {
                    Some(e.from.0)
                } else {
                    None
                };
                if let Some(m) = hit {
                    if seen.insert(m) {
                        stack.push(m);
                    }
                }
            }
        }
        self.sel_set = seen;
        self.selected = None;
    }

    /// World offset of each node (in `selection_spec`'s sorted-id order) from the selection's
    /// top-left corner — so paste can reproduce the copied arrangement.
    pub(crate) fn selection_offsets(&self, ids: &[usize]) -> Vec<eframe::egui::Vec2> {
        let mut sorted: Vec<usize> = ids.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let min = sorted
            .iter()
            .filter_map(|&i| self.layout.rects.get(i).map(|r| r.min))
            .fold(None, |acc: Option<eframe::egui::Pos2>, p| {
                Some(acc.map_or(p, |a| a.min(p)))
            });
        let Some(min) = min else { return Vec::new() };
        sorted
            .iter()
            .map(|&i| {
                self.layout
                    .rects
                    .get(i)
                    .map(|r| r.min - min)
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Copy the selected subgraph (nodes + internal edges) to the clipboard, remembering each
    /// node's relative position so paste keeps the arrangement.
    pub(crate) fn copy_selection(&mut self) {
        let ids = self.selection_ids();
        if ids.is_empty() {
            return;
        }
        let offsets = self.selection_offsets(&ids);
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        let comps = self.capture_clip_composites(&sorted);
        match self.selection_spec(&ids) {
            Some(spec) => {
                let n = spec.nodes.len();
                self.clipboard = Some(spec);
                self.clipboard_layout = offsets;
                self.clipboard_composites = comps;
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
        let offsets = self.clipboard_layout.clone();
        // Anti-stack: if the paste would land exactly on an existing node (e.g. Ctrl+V with the
        // cursor still over the copied node), nudge it off so it's visibly separate — otherwise it
        // looks like "nothing happened".
        let mut base = self.last_cursor_world;
        let first = offsets.first().copied().unwrap_or_default();
        let occupied: Vec<eframe::egui::Pos2> = self
            .view
            .nodes
            .iter()
            .filter(|n| !n.dead)
            .filter_map(|n| self.layout.rects.get(n.id.0).map(|r| r.min))
            .collect();
        let mut guard = 0;
        while guard < 40
            && occupied
                .iter()
                .any(|p| (*p - (base + first)).length() < 12.0)
        {
            base += eframe::egui::vec2(30.0, 30.0);
            guard += 1;
        }
        let comps = self.clipboard_composites.clone();
        for (i, ns) in spec.nodes.iter().enumerate() {
            // A composite slot rebuilds from its captured CompositeInfo (its `config` is null);
            // everything else builds from the serde factory.
            let (id, add_action) = if let Some(cc) = comps.iter().find(|c| c.local == i) {
                match self.instantiate_clip_composite(cc) {
                    Some((nid, action)) => (nid.0, action),
                    None => {
                        self.edit_error = Some(format!("can't paste composite `{}`", cc.info.kind));
                        return;
                    }
                }
            } else {
                let Some(node) = self.node_registry.build(&ns.type_id, &ns.config) else {
                    self.edit_error = Some(format!("can't paste `{}` (no factory)", ns.type_id));
                    return;
                };
                let id = self.graph.add_boxed(node).0;
                (
                    id,
                    EditAction::AddNode {
                        id,
                        type_id: ns.type_id.clone(),
                        config: ns.config.clone(),
                    },
                )
            };
            local_to_new.push(id);
            // Keep the copied arrangement (offset from the selection's corner); fall back to a
            // rough grid if we have no captured layout (e.g. an older/foreign clipboard).
            let pos = base
                + offsets.get(i).copied().unwrap_or_else(|| {
                    eframe::egui::vec2((i as f32 % 3.0) * 190.0, (i as f32 / 3.0).floor() * 90.0)
                });
            self.manual_pos.insert(id, pos);
            actions.push(add_action);
            // Record the placement too, so redo restores it (AddNode alone doesn't carry a pos).
            actions.push(EditAction::MoveNode {
                id,
                before: None,
                after: (pos.x, pos.y),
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
        let offsets = self.selection_offsets(&ids);
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        let comps = self.capture_clip_composites(&sorted);
        if let Some(spec) = self.selection_spec(&ids) {
            // paste it offset from the originals, preserving the arrangement
            let anchor = ids
                .iter()
                .filter_map(|&i| self.layout.rects.get(i).map(|r| r.min))
                .fold(None, |acc: Option<eframe::egui::Pos2>, p| {
                    Some(acc.map_or(p, |a| a.min(p)))
                })
                .unwrap_or(self.last_cursor_world);
            self.last_cursor_world = anchor + eframe::egui::vec2(40.0, 40.0);
            self.clipboard = Some(spec);
            self.clipboard_layout = offsets;
            self.clipboard_composites = comps;
            self.paste_clipboard();
        }
    }

    /// Snap a world position to the layout grid (Blender's Ctrl-snap). 20-unit grid.
    pub(crate) fn snap_pos(p: eframe::egui::Pos2) -> eframe::egui::Pos2 {
        const GRID: f32 = 20.0;
        eframe::egui::pos2((p.x / GRID).round() * GRID, (p.y / GRID).round() * GRID)
    }

    /// Move each selected node's current position via a Compound of MoveNode (one undo). `f`
    /// maps a node's current top-left to its target.
    fn move_selected_with(
        &mut self,
        f: impl Fn(&Self, usize, eframe::egui::Pos2) -> eframe::egui::Pos2,
    ) {
        let ids = self.selection_ids();
        if ids.len() < 2 {
            return;
        }
        let mut moves = Vec::new();
        for &id in &ids {
            let Some(r) = self.layout.rects.get(id) else {
                continue;
            };
            let before = self.manual_pos.get(&id).map(|p| (p.x, p.y));
            let cur = r.min;
            let target = f(self, id, cur);
            if (target - cur).length() > 0.01 {
                self.manual_pos.insert(id, target);
                moves.push(crate::history::EditAction::MoveNode {
                    id,
                    before,
                    after: (target.x, target.y),
                });
            }
        }
        if !moves.is_empty() {
            self.relayout();
            match moves.len() {
                1 => self.push_edit(moves.into_iter().next().unwrap()),
                _ => self.push_edit(crate::history::EditAction::Compound(moves)),
            }
        }
    }

    /// Align the selection to a shared edge/axis. `axis`: "left"/"right"/"top"/"bottom"/"cx"/"cy".
    pub(crate) fn align_selected(&mut self, axis: &str) {
        let ids = self.selection_ids();
        let rects: Vec<eframe::egui::Rect> = ids
            .iter()
            .filter_map(|&i| self.layout.rects.get(i).copied())
            .collect();
        if rects.len() < 2 {
            return;
        }
        let target = match axis {
            "left" => rects.iter().map(|r| r.min.x).fold(f32::MAX, f32::min),
            "right" => rects.iter().map(|r| r.max.x).fold(f32::MIN, f32::max),
            "top" => rects.iter().map(|r| r.min.y).fold(f32::MAX, f32::min),
            "bottom" => rects.iter().map(|r| r.max.y).fold(f32::MIN, f32::max),
            _ => 0.0,
        };
        let axis = axis.to_string();
        self.move_selected_with(move |app, id, cur| {
            let sz = app.layout.rects[id].size();
            match axis.as_str() {
                "left" => eframe::egui::pos2(target, cur.y),
                "right" => eframe::egui::pos2(target - sz.x, cur.y),
                "top" => eframe::egui::pos2(cur.x, target),
                "bottom" => eframe::egui::pos2(cur.x, target - sz.y),
                _ => cur,
            }
        });
    }

    /// Evenly distribute the selection along an axis ("x" or "y") between its extremes.
    pub(crate) fn distribute_selected(&mut self, axis_x: bool) {
        let mut ids = self.selection_ids();
        if ids.len() < 3 {
            return;
        }
        ids.sort_by(|&a, &b| {
            let (ra, rb) = (self.layout.rects[a], self.layout.rects[b]);
            let (ka, kb) = if axis_x {
                (ra.min.x, rb.min.x)
            } else {
                (ra.min.y, rb.min.y)
            };
            ka.partial_cmp(&kb).unwrap_or(std::cmp::Ordering::Equal)
        });
        let first = self.layout.rects[*ids.first().unwrap()].min;
        let last = self.layout.rects[*ids.last().unwrap()].min;
        let n = ids.len() as f32 - 1.0;
        let step = if axis_x {
            (last.x - first.x) / n
        } else {
            (last.y - first.y) / n
        };
        let order: std::collections::HashMap<usize, usize> =
            ids.iter().enumerate().map(|(i, &id)| (id, i)).collect();
        self.move_selected_with(move |_app, id, cur| {
            let i = order[&id] as f32;
            if axis_x {
                eframe::egui::pos2(first.x + step * i, cur.y)
            } else {
                eframe::egui::pos2(cur.x, first.y + step * i)
            }
        });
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
        self.group_frames.push((name.clone(), ids.clone()));
        self.push_edit(EditAction::AddFrame {
            name: name.clone(),
            members: ids,
        });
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

    /// Value/constant nodes exist and are constructible for the scalar primitives, but not for
    /// large types like images.
    #[test]
    fn value_nodes_cover_scalars_but_not_images() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        for id in [
            "octans.value.u8",
            "octans.value.u16",
            "octans.value.u32",
            "octans.value.u64",
            "octans.value.i32",
            "octans.value.f32",
            "octans.math.value",   // f64
            "octans.math.integer", // i64
            "octans.logic.bool_value",
        ] {
            assert!(app.catalog.get(id).is_some(), "{id} is in the catalog");
            assert!(
                app.add_node_from_catalog(id).is_some(),
                "{id} is constructible"
            );
        }
        // No constant node for the big image type.
        assert!(
            app.catalog.get("octans.value.image").is_none(),
            "images aren't constructible as a constant"
        );
    }

    /// Smart-add: the catalog exposes Math's `op` options, and add_node_preset builds a Math node
    /// already in that mode (so searching "sin" adds a unary Math(sin)).
    #[test]
    fn smart_add_preset_builds_node_in_op_mode() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let math = app
            .catalog
            .get("octans.math.math")
            .expect("math in catalog");
        assert!(
            math.enums
                .iter()
                .any(|(f, opts)| *f == "op" && opts.contains(&"sin")),
            "catalog exposes Math's op enum"
        );
        let id = app
            .add_node_preset("octans.math.math", "op", "sin")
            .unwrap();
        assert_eq!(
            app.graph
                .node(id)
                .unwrap()
                .to_json()
                .get("op")
                .and_then(|v| v.as_str()),
            Some("sin"),
            "added in sin mode"
        );
        let ins: Vec<String> = app
            .graph
            .node(id)
            .unwrap()
            .inputs()
            .iter()
            .map(|p| p.name.to_string())
            .collect();
        assert_eq!(ins, vec!["a"], "sin is unary → only the `a` port");
    }

    /// Changing a VectorMath op reshapes its input ports (dynamic arity, like scalar Math) and
    /// prunes any wire into a port the new op no longer has.
    #[test]
    fn vector_math_reshapes_ports_and_prunes_on_op_change() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let vm = app.add_node_from_catalog("octans.vector.math").unwrap(); // op "add" → a, b
        let src = app
            .add_node_from_catalog("octans.vector.combine_xyz")
            .unwrap(); // out: vector
        assert!(
            app.try_connect(src, "vector", vm, "b"),
            "{:?}",
            app.edit_error
        );
        let ports = |app: &OctansApp| -> Vec<String> {
            app.graph
                .node(vm)
                .unwrap()
                .inputs()
                .iter()
                .map(|p| p.name.to_string())
                .collect()
        };
        assert_eq!(ports(&app), vec!["a", "b"], "add exposes a,b");
        // scale → ports (a, s); the wire into the now-absent `b` must be pruned.
        app.set_param_field(vm.0, "op", serde_json::json!("scale"));
        assert_eq!(ports(&app), vec!["a", "s"], "scale exposes a,s");
        assert!(
            !app.graph.has_edge(src, "vector", vm, "b"),
            "the wire into the dropped `b` port was pruned"
        );
    }

    /// Ctrl+Alt+G ungroups a group composite: its body inlines into the graph, the composite is
    /// removed, and one undo restores it.
    #[test]
    fn ungroup_inlines_body_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Blank);
        app.add_blank_zone("group");
        let cid = *app.composite_branches.keys().next().unwrap();
        let live = |app: &OctansApp| {
            app.graph
                .nodes()
                .filter(|(_, n)| n.node_type() != octans_core::TOMBSTONE_TYPE)
                .count()
        };
        let before = live(&app);
        app.selected = Some(NodeId(cid));
        app.ungroup_selected();
        assert_eq!(
            app.graph.node(NodeId(cid)).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "the composite node is removed"
        );
        assert!(
            !app.composite_branches.contains_key(&cid),
            "bookkeeping dropped"
        );
        assert!(
            live(&app) >= before,
            "the body was inlined (now {})",
            live(&app)
        );
        app.undo();
        assert_ne!(
            app.graph.node(NodeId(cid)).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "one undo restores the group"
        );
        assert!(
            app.composite_branches.contains_key(&cid),
            "composite bookkeeping restored"
        );
    }

    /// Alt+RMB lazy-connect wires two nodes regardless of drag direction: dragging the threshold
    /// onto the camera still makes cam.frame → threshold.image.
    #[test]
    fn lazy_connect_is_direction_agnostic() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        // "backwards" order: source=threshold, target=camera — camera takes no input, so it
        // falls back to camera→threshold.
        app.lazy_connect_nodes(thr.0, cam.0);
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "wired regardless of drag direction: {:?}",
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

    /// Paste reproduces the copied arrangement (relative offsets) rather than re-gridding.
    #[test]
    fn paste_preserves_relative_layout() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.manual_pos.insert(0, eframe::egui::pos2(0.0, 0.0));
        app.manual_pos.insert(1, eframe::egui::pos2(0.0, 90.0));
        app.relayout();
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.copy_selection();
        let before = app.graph.node_count();
        app.paste_clipboard();
        // new nodes are appended in sorted order: new[0]←node0, new[1]←node1
        let p0 = app.manual_pos[&before];
        let p1 = app.manual_pos[&(before + 1)];
        assert!(
            ((p1 - p0) - eframe::egui::vec2(0.0, 90.0)).length() < 0.01,
            "pasted pair keeps the 90px vertical offset (got {:?})",
            p1 - p0
        );
    }

    // ===================== undo/redo round-trips + invariants =====================

    #[test]
    fn add_node_undo_redo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let n = app.add_node_from_catalog("octans.math.math").unwrap();
        let dead = |app: &OctansApp, id: NodeId| {
            app.graph.node(id).unwrap().node_type() == octans_core::TOMBSTONE_TYPE
        };
        assert!(!dead(&app, n));
        app.undo();
        assert!(dead(&app, n), "undo removed the added node");
        app.redo();
        assert!(!dead(&app, n), "redo re-added it");
    }

    #[test]
    fn connect_undo_redo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        assert!(app.try_connect(cam, "frame", thr, "image"));
        app.undo();
        assert!(
            !app.graph.has_edge(cam, "frame", thr, "image"),
            "undo removed the wire"
        );
        app.redo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "redo restored the wire"
        );
    }

    #[test]
    fn disconnect_undo_restores() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let (cam, thr) = (NodeId(0), NodeId(1));
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        app.disconnect_edit(thr, "image");
        assert!(!app.graph.has_edge(cam, "frame", thr, "image"));
        app.undo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "undo restored the disconnected wire"
        );
    }

    #[test]
    fn param_edit_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let m = app.add_node_from_catalog("octans.math.math").unwrap();
        let op = |app: &OctansApp| {
            app.graph
                .node(m)
                .unwrap()
                .to_json()
                .get("op")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        assert_eq!(op(&app), "add");
        app.set_param_field(m.0, "op", serde_json::json!("multiply"));
        assert_eq!(op(&app), "multiply");
        app.undo();
        assert_eq!(op(&app), "add", "undo restored the op");
    }

    #[test]
    fn mute_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.selected = Some(NodeId(1));
        app.toggle_mute_selected();
        assert!(app.graph.is_muted(NodeId(1)));
        app.undo();
        assert!(!app.graph.is_muted(NodeId(1)), "undo un-muted");
        app.redo();
        assert!(app.graph.is_muted(NodeId(1)), "redo re-muted");
    }

    #[test]
    fn duplicate_plain_node_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let before = app.graph.node_count();
        app.duplicate_node(NodeId(1));
        assert_eq!(app.graph.node_count(), before + 1);
        assert_eq!(app.sel_set.len(), 1, "only the copy is selected");
        app.undo();
        assert_eq!(
            app.graph.node(NodeId(before)).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "one undo removed the duplicate"
        );
    }

    /// Copy-paste of a selection that INCLUDES a composite: its `to_json` is null, so paste
    /// rebuilds it from the captured CompositeInfo + private bodies instead of the serde factory.
    #[test]
    fn copy_paste_composite_reproduces_it() {
        let mut app = OctansApp::from_scene(SceneKind::Tracker);
        let map = *app.composite_branches.keys().next().unwrap();
        let kind = app.graph.node(NodeId(map)).unwrap().node_type().to_string();
        app.sel_set.insert(map);
        app.copy_selection();
        assert!(
            !app.clipboard_composites.is_empty(),
            "the composite was captured for the clipboard"
        );
        let comps_before = app.composite_branches.len();
        app.paste_clipboard();
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        assert_eq!(
            app.composite_branches.len(),
            comps_before + 1,
            "a composite was pasted"
        );
        let pasted = *app.sel_set.iter().next().unwrap();
        assert_ne!(pasted, map, "the paste is a new node");
        assert_eq!(
            app.graph.node(NodeId(pasted)).unwrap().node_type(),
            kind,
            "pasted composite has the same kind"
        );
        assert!(app.compile_error.is_none(), "pasted graph still compiles");
        app.undo();
        assert!(
            !app.composite_branches.contains_key(&pasted),
            "one undo removed the pasted composite"
        );
        app.redo();
        assert!(
            app.composite_branches.contains_key(&pasted),
            "redo restored the pasted composite"
        );
    }

    #[test]
    fn duplicate_composite_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Tracker);
        let map = *app.composite_branches.keys().next().unwrap();
        app.duplicate_node(NodeId(map));
        let dup = app
            .composite_branches
            .keys()
            .copied()
            .find(|&k| k != map)
            .expect("a duplicate composite exists");
        app.undo();
        assert!(
            !app.composite_branches.contains_key(&dup),
            "undo removed the duplicated composite's bookkeeping"
        );
        app.redo();
        assert!(
            app.composite_branches.contains_key(&dup),
            "redo restored the duplicated composite"
        );
    }

    #[test]
    fn pinned_positions_survive_unrelated_delete() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let p2 = app.layout.rects[2].min;
        app.delete_node(NodeId(4)); // delete a sink; node 2 must not move
        assert!(
            (app.layout.rects[2].min - p2).length() < 0.5,
            "an unrelated node moved after a delete (auto-tidy leaked)"
        );
    }

    #[test]
    fn pinned_positions_survive_a_disconnect() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let snap: Vec<(usize, eframe::egui::Pos2)> =
            (0..6).map(|i| (i, app.layout.rects[i].min)).collect();
        app.disconnect_edit(NodeId(2), "mask"); // blobcount's input
        for (i, p) in snap {
            assert!(
                (app.layout.rects[i].min - p).length() < 0.5,
                "node {i} moved after a disconnect"
            );
        }
    }

    #[test]
    fn make_links_is_one_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        app.manual_pos.insert(cam.0, eframe::egui::pos2(0.0, 0.0));
        app.manual_pos.insert(thr.0, eframe::egui::pos2(300.0, 0.0));
        app.relayout();
        app.sel_set.insert(cam.0);
        app.sel_set.insert(thr.0);
        app.make_links_selected();
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        app.undo(); // ONE undo should remove all F-made links
        assert!(
            !app.graph.has_edge(cam, "frame", thr, "image"),
            "F make-links undoes in one step"
        );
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
        // Ctrl+J is now undoable (was a direct mutation with no edit recorded).
        app.undo();
        assert_eq!(app.group_frames.len(), n, "frame removed by one undo");
        app.redo();
        assert_eq!(app.group_frames.len(), n + 1, "frame restored by redo");
    }

    /// X over a multi-selection deletes every selected node, and a single undo brings them all
    /// back (one Compound), including their wiring.
    #[test]
    fn delete_selection_removes_all_in_one_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.delete_selection();
        let dead = |app: &OctansApp, i: usize| {
            app.graph.node(NodeId(i)).unwrap().node_type() == octans_core::TOMBSTONE_TYPE
        };
        assert!(dead(&app, 0) && dead(&app, 1), "both deleted");
        app.undo();
        assert!(
            !dead(&app, 0) && !dead(&app, 1),
            "both restored by one undo"
        );
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "wire restored too"
        );
    }

    /// L grows the selection to the whole connected island (both directions).
    #[test]
    fn select_linked_grows_to_the_island() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // seed from the middle of the chain
        app.sel_set.insert(2);
        app.select_linked();
        // cam(0)→threshold(1)→blobcount(2)→probe(3)→{log(4), logfmt(5)} — all reachable.
        for i in 0..6 {
            assert!(app.sel_set.contains(&i), "node {i} in the island");
        }
    }

    /// Ctrl+X dissolves a node and heals its through-wire: deleting the threshold reconnects the
    /// camera straight to the blob-count.
    #[test]
    fn dissolve_reconnects_through_wire() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        let blobs = NodeId(2);
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        assert!(app.graph.has_edge(thr, "mask", blobs, "mask"));
        app.selected = Some(thr);
        app.dissolve_selection();
        assert_eq!(
            app.graph.node(thr).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "threshold dissolved"
        );
        assert!(
            app.graph.has_edge(cam, "frame", blobs, "mask"),
            "camera reconnected straight through to the blob-count"
        );
        app.undo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image")
                && app.graph.has_edge(thr, "mask", blobs, "mask"),
            "one undo restores the original chain"
        );
    }
}

#[cfg(test)]
mod align_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use eframe::egui::pos2;

    #[test]
    fn align_left_shares_x_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.manual_pos.insert(0, pos2(10.0, 0.0));
        app.manual_pos.insert(1, pos2(50.0, 40.0));
        app.manual_pos.insert(2, pos2(90.0, 80.0));
        app.relayout();
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.sel_set.insert(2);
        app.align_selected("left");
        let x = |i: usize| app.layout.rects[i].min.x;
        assert!(
            (x(0) - x(1)).abs() < 0.01 && (x(1) - x(2)).abs() < 0.01,
            "shared left edge"
        );
        app.undo();
        assert!(
            (app.layout.rects[1].min.x - 50.0).abs() < 0.01,
            "align undone in one step"
        );
    }

    #[test]
    fn distribute_even_spacing() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.manual_pos.insert(0, pos2(0.0, 0.0));
        app.manual_pos.insert(1, pos2(30.0, 0.0)); // uneven
        app.manual_pos.insert(2, pos2(300.0, 0.0));
        app.relayout();
        app.sel_set.insert(0);
        app.sel_set.insert(1);
        app.sel_set.insert(2);
        app.distribute_selected(true);
        let x = |i: usize| app.layout.rects[i].min.x;
        let (g1, g2) = (x(1) - x(0), x(2) - x(1));
        assert!((g1 - g2).abs() < 0.5, "even horizontal gaps: {g1} vs {g2}");
    }

    #[test]
    fn snap_pos_rounds_to_grid() {
        assert_eq!(OctansApp::snap_pos(pos2(23.0, 57.0)), pos2(20.0, 60.0));
    }

    /// Batch-edit: "copy settings to selected" pushes the active node's config onto every OTHER
    /// selected node of the same type (and only that type), as one undo step.
    #[test]
    fn copy_settings_to_selected_batches_same_type_config() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let a = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 5.0 }))
            .unwrap();
        let b = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        // a different type in the selection must be left untouched
        let other = app.add_node_from_catalog("octans.std.threshold").unwrap();
        app.sel_set.insert(a.0);
        app.sel_set.insert(b.0);
        app.sel_set.insert(other.0);
        app.selected = Some(a);
        assert_eq!(
            app.copy_settings_targets(),
            1,
            "only the same-type sibling counts"
        );
        app.copy_settings_to_selected();
        assert_eq!(
            app.graph.node(b).unwrap().to_json()["value"],
            serde_json::json!(5.0),
            "b took a's value"
        );
        app.undo();
        assert_eq!(
            app.graph.node(b).unwrap().to_json()["value"],
            serde_json::json!(1.0),
            "one undo reverted the batch"
        );
    }
}

#[cfg(test)]
mod splice_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    /// Regression (review): splicing onto a node whose target input is ALREADY fed must not lose
    /// that pre-existing feeder on undo.
    #[test]
    fn splice_preserves_a_preexisting_input_feeder_on_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // build: src→X.image (X = invert, its image input pre-fed), plus a separate A→B image wire
        let src = app
            .add_node_from_catalog("octans.std.synthetic_camera")
            .unwrap();
        let x = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.try_connect(src, "frame", x, "image"));
        let a = app
            .add_node_from_catalog("octans.std.synthetic_camera")
            .unwrap();
        let bnode = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.try_connect(a, "frame", bnode, "image"));
        // splice X onto the A→bnode wire (X.image is already fed by src)
        assert!(app.splice_node_into_edge(x, a, "frame", bnode, "image"));
        app.undo();
        // the original src→X.image must survive
        assert!(
            app.graph.has_edge(src, "frame", x, "image"),
            "pre-existing feeder into the spliced node was preserved through undo"
        );
        assert!(
            app.graph.has_edge(a, "frame", bnode, "image"),
            "A→B restored"
        );
    }

    /// A reroute dropped on a wire adapts to that wire's type (the palette reroute is f64, but it
    /// can splice an image wire — retyping itself to image).
    #[test]
    fn reroute_adapts_to_the_wire_type_on_splice() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let (cam, thr) = (NodeId(0), NodeId(1));
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "an image wire"
        );
        let rr = app.add_node_from_catalog("octans.core.reroute").unwrap(); // f64 by default
        assert!(
            app.splice_node_into_edge(rr, cam, "frame", thr, "image"),
            "reroute splices onto the image wire (adapts its type)"
        );
        assert!(app.graph.edges().any(|e| e.from == cam && e.to == rr));
        assert!(app.graph.edges().any(|e| e.from == rr && e.to == thr));
        assert_eq!(
            app.graph.node(rr).unwrap().outputs()[0].ty.id,
            "octans.std.image",
            "the reroute retyped to the wire's element type"
        );
    }

    /// Dropping a node on the cam→threshold wire splices it: cam→X and X→threshold, the direct
    /// edge gone; one undo restores the original wire and removes the splice.
    #[test]
    fn splice_node_into_edge_rewires_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        // an invert passes image→image, so it can sit on this wire
        let inv = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.splice_node_into_edge(inv, cam, "frame", thr, "image"));

        assert!(
            !app.graph.has_edge(cam, "frame", thr, "image"),
            "direct wire replaced"
        );
        assert!(
            app.graph.edges().any(|e| e.from == cam && e.to == inv),
            "cam→invert"
        );
        assert!(
            app.graph.edges().any(|e| e.from == inv && e.to == thr),
            "invert→threshold"
        );

        app.undo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "original wire restored"
        );
        assert!(
            !app.graph.edges().any(|e| e.from == inv && e.to == thr),
            "splice removed"
        );
    }

    /// The wire link-menu's "Insert Reroute": adds a reroute on the wire, rewires through it, and
    /// undoes in ONE step.
    #[test]
    fn insert_reroute_on_edge_splices_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        let before = app.graph.node_count();
        app.insert_reroute_on_edge(cam, "frame", thr, "image", eframe::egui::pos2(100.0, 100.0));
        assert!(
            !app.graph.has_edge(cam, "frame", thr, "image"),
            "direct wire replaced by the reroute"
        );
        let reroute = (before..app.graph.node_count())
            .find(|&i| app.graph.node(NodeId(i)).unwrap().node_type() == "octans.core.reroute")
            .map(NodeId);
        let reroute = reroute.expect("a reroute node was added");
        assert!(app.graph.edges().any(|e| e.from == cam && e.to == reroute));
        assert!(app.graph.edges().any(|e| e.from == reroute && e.to == thr));
        // one undo reverses BOTH the add and the splice
        app.undo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "one undo restored the original wire"
        );
        assert_eq!(
            app.graph.node(reroute).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "the inserted reroute was removed too"
        );
    }

    /// Cross-window paste: a subgraph copied in one app serializes to OS-clipboard text and pastes
    /// into a FRESH app (its in-memory clipboard empty) via that text alone.
    #[test]
    fn os_clipboard_text_round_trips_into_a_fresh_app() {
        let mut src = OctansApp::from_scene(SceneKind::Diagnostics);
        src.sel_set.insert(0);
        src.sel_set.insert(1);
        src.copy_selection();
        let text = src
            .clipboard_to_text()
            .expect("clipboard serialized to text");

        let mut dst = OctansApp::from_scene(SceneKind::Diagnostics);
        assert!(dst.clipboard.is_none(), "fresh app has an empty clipboard");
        assert!(
            dst.load_clipboard_from_text(&text),
            "our doc was recognised"
        );
        let before = dst.graph.node_count();
        dst.paste_clipboard();
        assert_eq!(
            dst.graph.node_count(),
            before + 2,
            "two nodes pasted from text"
        );
        assert!(
            !dst.load_clipboard_from_text("not our clipboard"),
            "foreign text is ignored"
        );
    }

    /// A copied COMPOSITE survives the OS-clipboard text round-trip (its bodies travel along).
    #[test]
    fn os_clipboard_text_carries_composites() {
        let mut src = OctansApp::from_scene(SceneKind::Tracker);
        let map = *src.composite_branches.keys().next().unwrap();
        src.sel_set.insert(map);
        src.copy_selection();
        let text = src.clipboard_to_text().unwrap();

        let mut dst = OctansApp::from_scene(SceneKind::Tracker);
        assert!(dst.load_clipboard_from_text(&text));
        assert!(
            !dst.clipboard_composites.is_empty(),
            "composite carried in the text"
        );
        let comps_before = dst.composite_branches.len();
        dst.paste_clipboard();
        assert!(dst.edit_error.is_none(), "{:?}", dst.edit_error);
        assert_eq!(
            dst.composite_branches.len(),
            comps_before + 1,
            "composite pasted from text"
        );
    }

    /// The link-menu's "Delete Link" drops just that wire, undoably.
    #[test]
    fn wire_menu_delete_link_removes_the_wire() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        assert!(app.graph.has_edge(cam, "frame", thr, "image"));
        app.disconnect_edit(thr, "image");
        assert!(
            !app.graph.has_edge(cam, "frame", thr, "image"),
            "link deleted"
        );
        app.undo();
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "undo restored it"
        );
    }
}
