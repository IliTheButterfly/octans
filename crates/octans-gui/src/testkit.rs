//! Headless UI-driving test harness.
//!
//! Static screenshots can't reveal *interaction* bugs (a drag stealing a gesture, a click that
//! doesn't select, a shortcut that never fires). This harness feeds synthetic egui input —
//! pointer moves, clicks, drags (by any button), key presses, clipboard events — through a REAL
//! `egui::Context` running `OctansApp::{handle_keys, canvas_ui}`, so the actual interaction
//! pipeline (drag detection, hit-testing, pan, knife, wiring) runs exactly as with a window.
//!
//! egui's interaction state is stateful across frames (a drag = press on one frame, movement on
//! the next), so gestures are driven over several `frame()`s just like real input arrives.

use crate::{scene::SceneKind, OctansApp};
use eframe::egui::{self, pos2, vec2, Event, Key, Modifiers, PointerButton, Pos2, Rect};

/// Canvas size the harness reports to egui (no side panels — the canvas fills it from (0,0)).
const SCREEN: egui::Vec2 = egui::vec2(1200.0, 800.0);

pub(crate) struct Harness {
    pub app: OctansApp,
    ctx: egui::Context,
    queue: Vec<Event>,
    mods: Modifiers,
    pos: Pos2,
}

/// Ctrl held (Linux `command` == ctrl).
pub(crate) fn ctrl() -> Modifiers {
    Modifiers {
        ctrl: true,
        command: true,
        ..Default::default()
    }
}
pub(crate) fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}
pub(crate) fn ctrl_shift() -> Modifiers {
    Modifiers {
        ctrl: true,
        command: true,
        shift: true,
        ..Default::default()
    }
}
pub(crate) fn alt() -> Modifiers {
    Modifiers {
        alt: true,
        ..Default::default()
    }
}

impl Harness {
    pub fn new(scene: SceneKind) -> Self {
        let mut h = Self {
            app: OctansApp::from_scene(scene),
            ctx: egui::Context::default(),
            queue: Vec::new(),
            mods: Modifiers::default(),
            pos: pos2(-1000.0, -1000.0),
        };
        // Warm up (canvas_size/containers settle), then frame the graph so nodes are on-screen.
        h.frame();
        h.app.fit_view();
        h.frame();
        h
    }

    fn run_frame(&mut self) {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), SCREEN)),
            modifiers: self.mods,
            events: std::mem::take(&mut self.queue),
            focused: true,
            ..Default::default()
        };
        let app = &mut self.app;
        let ctx = self.ctx.clone();
        let _ = ctx.run(raw, |ctx| {
            app.handle_keys(ctx);
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| app.canvas_ui(ui));
        });
    }

    pub fn frame(&mut self) {
        self.run_frame();
    }

    /// Hold these modifiers on subsequent events until changed.
    pub fn with_mods(&mut self, m: Modifiers) -> &mut Self {
        self.mods = m;
        self
    }
    pub fn clear_mods(&mut self) -> &mut Self {
        self.mods = Modifiers::default();
        self
    }

    fn move_to(&mut self, p: Pos2) {
        self.pos = p;
        self.queue.push(Event::PointerMoved(p));
    }
    fn button(&mut self, p: Pos2, b: PointerButton, pressed: bool) {
        self.pos = p;
        self.queue.push(Event::PointerButton {
            pos: p,
            button: b,
            pressed,
            modifiers: self.mods,
        });
    }

    /// Full click of `button` at screen `p` (down + up), spread across frames.
    pub fn click(&mut self, p: Pos2, button: PointerButton) -> &mut Self {
        self.move_to(p);
        self.frame();
        self.button(p, button, true);
        self.frame();
        self.button(p, button, false);
        self.frame();
        self
    }

    /// Drag `button` from `a` to `to` (down, move through the midpoint + end, up) — enough frames
    /// and travel that egui registers a drag, not a click.
    pub fn drag(&mut self, button: PointerButton, a: Pos2, to: Pos2) -> &mut Self {
        self.move_to(a);
        self.frame();
        self.button(a, button, true);
        self.frame();
        self.move_to(a + (to - a) * 0.5);
        self.frame();
        self.move_to(to);
        self.frame();
        self.button(to, button, false);
        self.frame();
        self
    }

    /// Press+release a key with the current modifiers.
    pub fn key(&mut self, key: Key) -> &mut Self {
        for pressed in [true, false] {
            self.queue.push(Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: self.mods,
            });
            self.frame();
        }
        self
    }

    /// Inject a raw event (e.g. `Event::Copy`) and run a frame.
    pub fn raw_event(&mut self, e: Event) -> &mut Self {
        self.queue.push(e);
        self.frame();
        self
    }

    /// Screen centre of a node's box (canvas origin is (0,0) here).
    pub fn node_center(&self, id: usize) -> Pos2 {
        self.app
            .camera
            .to_screen(self.app.layout.rects[id].center(), pos2(0.0, 0.0))
    }
    /// A clearly-empty screen point (far below/right of a small graph, clear of the minimap).
    pub fn empty_point(&self) -> Pos2 {
        pos2(500.0, 520.0)
    }

    /// Screen position of a plain node's output pin on row `row` (right edge).
    pub fn out_pin(&self, id: usize, row: usize) -> Pos2 {
        let r = self.app.layout.rects[id];
        let wy = r.top() + crate::layout::TITLE_H + (row as f32 + 0.5) * crate::layout::PIN_ROW;
        self.app
            .camera
            .to_screen(pos2(r.right(), wy), pos2(0.0, 0.0))
    }
    /// Screen position of a plain node's input pin on row `row` (left edge).
    pub fn in_pin(&self, id: usize, row: usize) -> Pos2 {
        let r = self.app.layout.rects[id];
        let wy = r.top() + crate::layout::TITLE_H + (row as f32 + 0.5) * crate::layout::PIN_ROW;
        self.app
            .camera
            .to_screen(pos2(r.left(), wy), pos2(0.0, 0.0))
    }

    /// First live node whose type id contains `needle`.
    pub fn find(&self, needle: &str) -> Option<usize> {
        self.app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type().contains(needle))
            .map(|(id, _)| id.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::PointerButton::{Primary, Secondary};
    use octans_core::NodeId;

    // --- harness self-validation: the well-understood behaviors must reproduce ---

    #[test]
    fn plain_click_selects_the_node() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let c = h.node_center(0);
        h.click(c, Primary);
        assert_eq!(
            h.app.selected,
            Some(NodeId(0)),
            "clicking a node selects it"
        );
    }

    #[test]
    fn primary_drag_on_empty_canvas_pans() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let before = h.app.camera.pan;
        let e = h.empty_point();
        h.drag(Primary, e, e + vec2(-120.0, 0.0));
        assert!(
            (h.app.camera.pan.x - before.x).abs() > 40.0,
            "primary drag on empty canvas pans (Δ={:?})",
            h.app.camera.pan - before
        );
    }

    // --- the reported bugs ---

    /// Ctrl+RMB knife must CUT the wire it crosses and must NOT pan (the "drag takes over" bug).
    #[test]
    fn ctrl_rmb_knife_cuts_a_wire_and_does_not_pan() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = NodeId(1);
        assert!(h.app.graph.has_edge(cam, "frame", thr, "image"));
        let pan_before = h.app.camera.pan;
        // vertical slash midway between cam and threshold, spanning the wire's row.
        let c0 = h.node_center(0);
        let c1 = h.node_center(1);
        let midx = (c0.x + c1.x) * 0.5;
        let y = (c0.y + c1.y) * 0.5;
        h.with_mods(ctrl());
        h.drag(Secondary, pos2(midx, y - 60.0), pos2(midx, y + 60.0));
        h.clear_mods();
        h.frame();
        assert!(
            !h.app.graph.has_edge(cam, "frame", thr, "image"),
            "Ctrl+RMB knife severed the wire"
        );
        assert!(
            (h.app.camera.pan - pan_before).length() < 1.0,
            "knife did not pan the canvas (Δ={:?})",
            h.app.camera.pan - pan_before
        );
    }

    /// Alt+RMB lazy-connect must wire the two nodes and must NOT pan.
    #[test]
    fn alt_rmb_lazy_connect_wires_nodes_without_panning() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let cam = NodeId(0);
        // a fresh, unconnected threshold to connect to
        let thr = h.app.add_node_from_catalog("octans.std.threshold").unwrap();
        h.app.manual_pos.insert(cam.0, pos2(0.0, 0.0));
        h.app.manual_pos.insert(thr.0, pos2(0.0, 260.0));
        h.app.relayout();
        h.app.fit_view();
        h.frame();
        let pan_before = h.app.camera.pan;
        h.with_mods(alt());
        h.drag(Secondary, h.node_center(cam.0), h.node_center(thr.0));
        h.clear_mods();
        h.frame();
        assert!(
            h.app.graph.has_edge(cam, "frame", thr, "image"),
            "Alt+RMB lazy-connect wired cam.frame → threshold.image ({:?})",
            h.app.edit_error
        );
        assert!(
            (h.app.camera.pan - pan_before).length() < 1.0,
            "lazy-connect did not pan"
        );
    }

    /// Ctrl+Shift+click a node pins its output preview (Node Wrangler link-to-viewer).
    #[test]
    fn ctrl_shift_click_pins_preview() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.with_mods(ctrl_shift());
        let c = h.node_center(2);
        h.click(c, Primary);
        h.clear_mods();
        assert!(
            h.app.previewed.contains(&2),
            "Ctrl+Shift+click pinned the node's preview"
        );
    }

    /// Copy then Paste (delivered as egui Copy/Paste EVENTS, as egui-winit produces for Ctrl+C/V)
    /// duplicates the selected subgraph.
    #[test]
    fn copy_paste_via_events_adds_nodes() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        // select cam + threshold
        h.app.sel_set.insert(0);
        h.app.sel_set.insert(1);
        let before = h.app.graph.node_count();
        h.raw_event(Event::Copy);
        assert!(h.app.clipboard.is_some(), "Copy event captured a clipboard");
        h.raw_event(Event::Paste(String::new()));
        assert_eq!(
            h.app.graph.node_count(),
            before + 2,
            "Paste event added the two copied nodes"
        );
    }

    /// Shift+drag rubber-bands a box that selects the nodes it covers.
    #[test]
    fn shift_drag_box_selects() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        // Pin node 0 at a known spot with a known camera so the box provably covers it.
        h.app.camera = crate::Camera::default();
        h.app.manual_pos.insert(0, pos2(100.0, 100.0));
        h.app.relayout();
        h.frame();
        h.with_mods(shift());
        h.drag(Primary, pos2(10.0, 10.0), pos2(420.0, 360.0));
        h.clear_mods();
        assert!(
            h.app.sel_set.contains(&0),
            "shift-drag box selected the covered node (sel={:?})",
            h.app.sel_set
        );
    }

    /// Pressing X (no modifiers) deletes the active selection.
    #[test]
    fn x_key_deletes_selection() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.app.selected = Some(NodeId(1));
        h.key(Key::X);
        assert_eq!(
            h.app.graph.node(NodeId(1)).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "X deleted the selected node"
        );
    }

    // --- second batch of reported bugs (write failing, then fix) ---

    #[test]
    fn diag_paste_camera_sim() {
        let mut h = Harness::new(SceneKind::Tracker);
        let cam = h.find("camera_sim").expect("tracker has a camera_sim");
        h.app.sel_set.clear();
        h.app.sel_set.insert(cam);
        let before = h.app.graph.node_count();
        h.raw_event(Event::Copy);
        h.raw_event(Event::Paste(String::new()));
        assert_eq!(
            h.app.graph.node_count(),
            before + 1,
            "pasting a camera_sim adds a node (clipboard err: {:?}, io: {:?})",
            h.app.edit_error,
            h.app.io_status
        );
    }

    #[test]
    fn diag_duplicate_map_composite() {
        let mut h = Harness::new(SceneKind::Tracker);
        let map = h
            .find("map")
            .or_else(|| h.app.composite_branches.keys().next().copied());
        let map = map.expect("tracker has a composite");
        let before = h.app.graph.node_count();
        h.app.duplicate_node(NodeId(map));
        assert!(
            h.app.graph.node_count() > before,
            "duplicating a composite adds a node (err: {:?})",
            h.app.edit_error
        );
    }

    #[test]
    fn diag_cut_link_does_not_move_nodes() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        // snapshot positions
        let before: Vec<(usize, egui::Pos2)> = h
            .app
            .view
            .nodes
            .iter()
            .filter(|n| !n.dead)
            .map(|n| (n.id.0, h.app.layout.rects[n.id.0].min))
            .collect();
        // cut cam→threshold with a Ctrl+RMB slash
        let c0 = h.node_center(0);
        let c1 = h.node_center(1);
        let midx = (c0.x + c1.x) * 0.5;
        let y = (c0.y + c1.y) * 0.5;
        h.with_mods(ctrl());
        h.drag(Secondary, pos2(midx, y - 60.0), pos2(midx, y + 60.0));
        h.clear_mods();
        h.frame();
        for (id, p0) in before {
            let p1 = h.app.layout.rects[id].min;
            assert!(
                (p1 - p0).length() < 0.5,
                "node {id} moved after a cut ({p0:?} → {p1:?})"
            );
        }
    }

    #[test]
    fn diag_group_input_edit_propagates_to_composite() {
        let mut h = Harness::new(SceneKind::Tracker);
        let cid = *h
            .app
            .composite_branches
            .keys()
            .next()
            .expect("tracker has a composite");
        let inputs = |h: &Harness| h.app.graph.node(NodeId(cid)).unwrap().inputs().len();
        let before = inputs(&h);
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("body has a Group Input");
        h.app.add_group_port(gi.0, "gain", "octans.f64");
        h.app.pop_level();
        assert_eq!(
            inputs(&h),
            before + 1,
            "adding a group input adds a matching input port on the composite node (err {:?})",
            h.app.edit_error
        );
    }

    #[test]
    fn diag_group_retype_propagates_to_composite() {
        let mut h = Harness::new(SceneKind::Tracker);
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        h.app.add_group_port(gi.0, "amt", "octans.f64");
        h.app.retype_group_port(gi.0, "amt", "octans.i64");
        h.app.pop_level();
        let has_i64 = h
            .app
            .graph
            .node(NodeId(cid))
            .unwrap()
            .inputs()
            .iter()
            .any(|p| p.ty.id == "octans.i64");
        assert!(
            has_i64,
            "the retyped group input (i64) shows on the composite node; ports: {:?}",
            h.app
                .graph
                .node(NodeId(cid))
                .unwrap()
                .inputs()
                .iter()
                .map(|p| (p.name, p.ty.id))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn diag_blank_group_interface_propagates() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("group");
        let cid = *h
            .app
            .composite_branches
            .keys()
            .next()
            .expect("blank group placed");
        let inputs = |h: &Harness| h.app.graph.node(NodeId(cid)).unwrap().inputs().len();
        let before = inputs(&h);
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("blank group body has a Group Input");
        h.app.add_group_port(gi.0, "x", "octans.f64");
        h.app.pop_level();
        assert_eq!(
            inputs(&h),
            before + 1,
            "a freshly-created group's added input shows on the group node (err {:?})",
            h.app.edit_error
        );
    }

    #[test]
    fn diag_group_rename_keeps_external_wire() {
        let mut h = Harness::new(SceneKind::Tracker);
        let cid = *h.app.composite_branches.keys().next().unwrap();
        // an external node feeding one of the composite's input ports
        let ext = h
            .app
            .graph
            .edges()
            .find(|e| e.to.0 == cid)
            .map(|e| e.to_port.to_string());
        let Some(old_port) = ext else {
            return; // composite has no external input wire in this scene — nothing to check
        };
        let ext_wires = |h: &Harness| h.app.graph.edges().filter(|e| e.to.0 == cid).count();
        let before = ext_wires(&h);
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        // rename the gi port that backs the composite's fed input port
        if h.app
            .graph
            .node(gi)
            .unwrap()
            .outputs()
            .iter()
            .any(|p| p.name == old_port)
        {
            h.app.rename_group_port(gi.0, &old_port, "renamed_in");
        }
        h.app.pop_level();
        assert_eq!(
            ext_wires(&h),
            before,
            "external wire into the composite survives a group-port rename (migrated)"
        );
    }

    // ===================== broad interaction coverage =====================

    #[test]
    fn select_all_then_x_deletes_everything() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.key(Key::A); // SelectAll
        assert!(!h.app.sel_set.is_empty(), "A selected all");
        h.key(Key::X); // delete the whole selection (was the A-then-X dead-key bug)
        let alive = h
            .app
            .graph
            .nodes()
            .filter(|(_, n)| n.node_type() != octans_core::TOMBSTONE_TYPE)
            .count();
        assert_eq!(alive, 0, "A then X deletes every node");
    }

    #[test]
    fn alt_a_deselects() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.key(Key::A);
        h.with_mods(alt());
        h.key(Key::A); // DeselectAll
        h.clear_mods();
        assert!(h.app.sel_set.is_empty() && h.app.selected.is_none());
    }

    #[test]
    fn shift_click_extends_selection() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(0), Primary);
        h.with_mods(shift());
        h.click(h.node_center(1), Primary);
        h.clear_mods();
        assert!(h.app.sel_set.contains(&0) && h.app.sel_set.contains(&1));
    }

    #[test]
    fn esc_clears_selection() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(0), Primary);
        assert!(h.app.selected.is_some());
        h.key(Key::Escape);
        assert!(h.app.selected.is_none() && h.app.sel_set.is_empty());
    }

    #[test]
    fn m_toggles_mute_on_selection() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        h.key(Key::M);
        assert!(h.app.graph.is_muted(NodeId(1)), "M muted the node");
        h.key(Key::M); // still selected → toggles back
        assert!(!h.app.graph.is_muted(NodeId(1)), "M un-muted it");
    }

    #[test]
    fn h_collapses_selected_node() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        h.key(Key::H);
        assert!(h.app.node_collapsed.contains(&1), "H collapsed the node");
        h.key(Key::H);
        assert!(!h.app.node_collapsed.contains(&1), "H expanded it again");
    }

    #[test]
    fn p_toggles_preview() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        h.key(Key::P);
        assert!(h.app.previewed.contains(&1));
    }

    #[test]
    fn l_selects_the_linked_island() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(2), Primary); // middle of the chain
        h.key(Key::L);
        // diagnostics is one connected chain → all reachable
        for i in 0..6 {
            assert!(h.app.sel_set.contains(&i), "node {i} linked");
        }
    }

    #[test]
    fn node_primary_drag_moves_it() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let before = h.app.layout.rects[1].min;
        let c = h.node_center(1);
        h.drag(Primary, c, c + vec2(120.0, 40.0));
        let after = h.app.layout.rects[1].min;
        assert!(
            (after - before).length() > 20.0,
            "node moved with a primary drag ({before:?} → {after:?})"
        );
    }

    #[test]
    fn undo_redo_a_node_delete() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        h.key(Key::X);
        let dead = |h: &Harness| {
            h.app.graph.node(NodeId(1)).unwrap().node_type() == octans_core::TOMBSTONE_TYPE
        };
        assert!(dead(&h), "deleted");
        h.with_mods(ctrl());
        h.key(Key::Z); // undo
        h.clear_mods();
        assert!(!dead(&h), "undo restored the node");
        h.with_mods(ctrl());
        h.key(Key::Y); // redo
        h.clear_mods();
        assert!(dead(&h), "redo re-deleted it");
    }

    #[test]
    fn grab_g_moves_selection_and_commits() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        let before = h.app.layout.rects[1].min;
        // move cursor, press G to grab, move, click to commit
        let start = h.node_center(1);
        h.move_to(start);
        h.frame();
        h.key(Key::G);
        h.move_to(start + vec2(150.0, 0.0));
        h.frame();
        h.click(start + vec2(150.0, 0.0), Primary); // commit
        let after = h.app.layout.rects[1].min;
        assert!(
            (after.x - before.x) > 40.0,
            "G grab moved the node ({before:?} → {after:?})"
        );
        assert!(h.app.move_mode.is_none(), "grab committed");
    }

    #[test]
    fn grab_g_cancels_on_escape() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.node_center(1), Primary);
        let before = h.app.layout.rects[1].min;
        let start = h.node_center(1);
        h.move_to(start);
        h.frame();
        h.key(Key::G);
        h.move_to(start + vec2(150.0, 0.0));
        h.frame();
        h.key(Key::Escape); // cancel
        let after = h.app.layout.rects[1].min;
        assert!(
            (after - before).length() < 1.0,
            "Esc restored the pre-grab position"
        );
    }

    #[test]
    fn drag_output_pin_to_input_connects() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let thr = h.app.add_node_from_catalog("octans.std.threshold").unwrap();
        // place both at known spots, well apart, near the default camera
        h.app.manual_pos.insert(cam.0, pos2(60.0, 120.0));
        h.app.manual_pos.insert(thr.0, pos2(460.0, 120.0));
        h.app.relayout();
        h.frame();
        assert!(!h.app.graph.has_edge(cam, "frame", thr, "image"));
        let from = h.out_pin(cam.0, 0); // "frame"
        let to = h.in_pin(thr.0, 0); // "image"
        h.drag(Primary, from, to);
        assert!(
            h.app.graph.has_edge(cam, "frame", thr, "image"),
            "dragging output→input made the wire"
        );
    }

    /// The fib strategy is a visible, openable container: enter it, edit a branch, exit — the
    /// Renaming a strategy case renames its backing template GLOBALLY — the branch, the tab label,
    /// the `templates` entry, `private_bodies`, and the breadcrumb all move to the new name; the
    /// old name vanishes. One undo restores it.
    #[test]
    fn renaming_a_case_renames_the_template_globally() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("strategy");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        let old = h.app.composite_branches[&cid].branches[1].clone();
        assert!(
            old.starts_with('·'),
            "user-built case is a private ·zoneN body: {old}"
        );

        h.app.rename_case(cid, 1, "turbo");

        let info = &h.app.composite_branches[&cid];
        assert_eq!(info.branches[1], "turbo", "branch renamed");
        assert_eq!(info.labels[1], "turbo", "tab label follows");
        assert!(
            h.app.templates.iter().any(|(n, _)| n == "turbo"),
            "templates entry renamed"
        );
        assert!(
            !h.app.templates.iter().any(|(n, _)| n == &old),
            "old name gone"
        );
        assert!(
            h.app.private_bodies.contains("turbo"),
            "private_bodies moved"
        );
        assert!(
            h.app.compile_error.is_none(),
            "still compiles: {:?}",
            h.app.compile_error
        );
        // the breadcrumb shows the new name when you enter the case
        h.app.branch_tab_of.insert(cid, 1);
        h.app.enter_composite(cid);
        assert!(h.app.edit_stack.last().unwrap().crumb.contains("turbo"));
        h.app.pop_level();

        // one undo restores the old name everywhere
        h.app.undo();
        assert_eq!(
            h.app.composite_branches[&cid].branches[1], old,
            "undo restored the branch"
        );
        assert!(
            h.app.templates.iter().any(|(n, _)| n == &old),
            "undo restored the template"
        );
        assert!(
            !h.app.templates.iter().any(|(n, _)| n == "turbo"),
            "new name gone after undo"
        );
    }

    /// change round-trips into the strategy's template (was impossible when code-authored).
    #[test]
    fn fib_strategy_is_openable_and_editable() {
        let mut h = Harness::new(SceneKind::Fib);
        let cid = *h.app.composite_branches.keys().next().unwrap();
        assert_eq!(h.app.composite_branches[&cid].kind, "strategy");
        h.app.enter_composite(cid);
        assert!(!h.app.edit_stack.is_empty(), "entered the strategy body");
        assert!(h.app.edit_error.is_none(), "{:?}", h.app.edit_error);
        // the "closed" branch body has its three math nodes visible (plus gi/go)
        let maths = h
            .app
            .graph
            .nodes()
            .filter(|(_, n)| n.node_type() == "octans.math.math")
            .count();
        assert_eq!(maths, 3, "closed variant: power/divide/round on the canvas");
        // edit the body (add a node), exit, and confirm it persisted into the template
        let before = h
            .app
            .templates
            .iter()
            .find(|(n, _)| n == "closed")
            .map(|(_, s)| s.nodes.len())
            .unwrap();
        h.app.add_node_from_catalog("octans.math.value").unwrap();
        h.app.pop_level();
        let after = h
            .app
            .templates
            .iter()
            .find(|(n, _)| n == "closed")
            .map(|(_, s)| s.nodes.len())
            .unwrap();
        assert_eq!(
            after,
            before + 1,
            "editing the branch persisted to its template"
        );
    }

    #[test]
    fn right_click_on_a_wire_opens_the_link_menu() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let (cam, thr) = (NodeId(0), NodeId(1));
        assert!(h.app.graph.has_edge(cam, "frame", thr, "image"));
        // spread the two nodes so the wire has a long, near-horizontal mid-span to click
        h.app.manual_pos.insert(cam.0, pos2(60.0, 120.0));
        h.app.manual_pos.insert(thr.0, pos2(460.0, 120.0));
        h.app.relayout();
        h.frame();
        let from = h.out_pin(cam.0, 0); // cam "frame"
        let to = h.in_pin(thr.0, 0); // threshold "image"
        let mid = from + (to - from) * 0.5; // mid-span, clear of both pins
        h.click(mid, Secondary);
        assert!(
            h.app.wire_menu.is_some(),
            "right-clicking the wire opened the link menu (not the add menu)"
        );
        assert!(
            h.app.add_menu_at.is_none(),
            "the add menu did not open over the wire"
        );
    }

    #[test]
    fn right_click_empty_space_opens_add_menu_not_link_menu() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        h.click(h.empty_point(), Secondary);
        assert!(h.app.add_menu_at.is_some(), "empty right-click opens Add");
        assert!(h.app.wire_menu.is_none(), "no wire under the cursor");
    }

    #[test]
    fn right_click_input_pin_disconnects() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let (cam, thr) = (NodeId(0), NodeId(1));
        assert!(h.app.graph.has_edge(cam, "frame", thr, "image"));
        // ensure known positions so the pin is where we click
        h.app.manual_pos.insert(thr.0, pos2(460.0, 120.0));
        h.app.relayout();
        h.frame();
        let pin = h.in_pin(thr.0, 0); // threshold "image"
        h.click(pin, Secondary);
        assert!(
            !h.app.graph.has_edge(cam, "frame", thr, "image"),
            "right-clicking a wired input pin disconnects it"
        );
    }

    /// Core save/load round-trip on a fully-serde scene (the diagnostics chain). Verifies the
    /// graph + edges survive a save→load. (NOTE: scenes using the generic `vec_const` source — the
    /// tracker — do NOT round-trip yet: `octans.std.vec_const` has no serde factory. See
    /// [`vec_const_scene_does_not_round_trip_yet`].)
    #[test]
    fn save_load_round_trips_a_serde_scene() {
        let path = std::env::temp_dir().join(format!("octans_rt_{}.json", std::process::id()));
        let p = path.to_string_lossy().to_string();
        let mut a = Harness::new(SceneKind::Diagnostics);
        a.app.graph_path = p.clone();
        let live = |h: &Harness| {
            h.app
                .graph
                .nodes()
                .filter(|(_, n)| n.node_type() != octans_core::TOMBSTONE_TYPE)
                .count()
        };
        let (n, edges) = (live(&a), a.app.graph.edges().count());
        a.app.save_graph();
        let mut b = Harness::new(SceneKind::Blank);
        b.app.graph_path = p.clone();
        b.app.load_graph();
        assert_eq!(
            live(&b),
            n,
            "node count round-trips (load: {:?})",
            b.app.io_status
        );
        assert_eq!(b.app.graph.edges().count(), edges, "edges round-trip");
        let _ = std::fs::remove_file(&path);
    }

    /// The tracker (which uses the generic `vec_const` source, incl. `VecConst<Proj>`) now
    /// round-trips through save/load.
    #[test]
    fn vec_const_scene_round_trips() {
        let path = std::env::temp_dir().join(format!("octans_vc_{}.json", std::process::id()));
        let p = path.to_string_lossy().to_string();
        let mut a = Harness::new(SceneKind::Tracker);
        a.app.graph_path = p.clone();
        let live = |h: &Harness| {
            h.app
                .graph
                .nodes()
                .filter(|(_, n)| n.node_type() != octans_core::TOMBSTONE_TYPE)
                .count()
        };
        let (n, edges) = (live(&a), a.app.graph.edges().count());
        a.app.save_graph();
        let mut b = Harness::new(SceneKind::Blank);
        b.app.graph_path = p.clone();
        b.app.load_graph();
        assert_eq!(
            live(&b),
            n,
            "tracker node count round-trips (load: {:?})",
            b.app.io_status
        );
        assert_eq!(
            b.app.graph.edges().count(),
            edges,
            "tracker edges round-trip"
        );
        let _ = std::fs::remove_file(&path);
    }

    // ===================== loop / group body integrity =====================

    fn live_nodes(h: &Harness) -> usize {
        h.app
            .graph
            .nodes()
            .filter(|(_, n)| n.node_type() != octans_core::TOMBSTONE_TYPE)
            .count()
    }

    #[test]
    fn loop_floating_node_survives_exit_and_reentry() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("loop");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        h.app.add_node_from_catalog("octans.math.value").unwrap(); // floating
        let inside = live_nodes(&h);
        h.app.pop_level();
        h.app.enter_composite(cid);
        assert_eq!(
            live_nodes(&h),
            inside,
            "a floating node in the loop body survives exit + re-entry"
        );
    }

    #[test]
    fn loop_feedback_portal_survives_exit_and_reentry() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("loop");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        h.app.add_feedback_ui(); // a z⁻¹ portal (reader + writer) inside the body
        let inside = live_nodes(&h);
        assert!(inside >= 4, "body has gi/go + feedback reader/writer");
        h.app.pop_level();
        // The loop with an interior portal now actually COMPILES (the engine used to assert
        // "a body group cannot contain portals" → the whole rebuild reverted).
        assert!(
            h.app.compile_error.is_none(),
            "a loop whose body contains a portal compiles: {:?}",
            h.app.compile_error
        );
        h.app.enter_composite(cid);
        assert_eq!(
            live_nodes(&h),
            inside,
            "a feedback portal in the loop body survives exit + re-entry (was total data loss)"
        );
    }

    #[test]
    fn loop_io_retype_propagates_to_the_loop_node() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("loop");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        let port = h.app.graph.node(gi).unwrap().outputs()[0].name.to_string();
        h.app.retype_group_port(gi.0, &port, "octans.i64");
        h.app.pop_level();
        let has_i64 = h
            .app
            .graph
            .node(NodeId(cid))
            .unwrap()
            .inputs()
            .iter()
            .any(|p| p.ty.id == "octans.i64");
        assert!(
            has_i64,
            "retyping a loop's IO port changes the loop node's port type; ports: {:?}",
            h.app
                .graph
                .node(NodeId(cid))
                .unwrap()
                .inputs()
                .iter()
                .map(|p| (p.name, p.ty.id))
                .collect::<Vec<_>>()
        );
    }

    /// A Simulation Zone is a first-class composite: create it, it registers as kind "sim", enters
    /// for editing, keeps its I/O in lockstep (like a loop), and the graph compiles.
    #[test]
    fn sim_zone_is_a_composite_and_keeps_io_matched() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("sim");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        assert_eq!(h.app.composite_branches[&cid].kind, "sim");
        assert!(
            h.app.compile_error.is_none(),
            "sim zone compiles: {:?}",
            h.app.compile_error
        );
        // node type is the sim composite
        assert_eq!(
            h.app.graph.node(NodeId(cid)).unwrap().node_type(),
            "octans.core.sim"
        );
        // enter, add a loop-through port on the input side, exit — in/out stay matched (lockstep)
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        h.app.add_group_port(gi.0, "vel", "octans.f64");
        h.app.pop_level();
        assert!(
            h.app.compile_error.is_none(),
            "sim compiles after an I/O edit"
        );
        let node = h.app.graph.node(NodeId(cid)).unwrap();
        // sim exposes `reset` + the loop-through inputs; inputs (minus reset) == outputs
        assert_eq!(
            node.inputs().len() - 1,
            node.outputs().len(),
            "sim keeps its fed-back in/out matched"
        );
    }

    #[test]
    fn loop_add_port_keeps_in_and_out_matched() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("loop");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        h.app.add_group_port(gi.0, "acc", "octans.f64");
        h.app.pop_level();
        let node = h.app.graph.node(NodeId(cid)).unwrap();
        // loop inputs = count + N loop-through; outputs = N loop-through. Adding one input must
        // add the matching output (else Loop::from_body's count assert reverts the whole thing).
        let ins = node.inputs().len();
        let outs = node.outputs().len();
        assert_eq!(
            ins,
            outs + 1,
            "loop keeps count + matched in/out (in={ins}, out={outs})"
        );
        assert!(
            node.outputs().iter().any(|p| p.name == "acc"),
            "the added port appears on BOTH sides"
        );
    }

    /// The implicit loop `index` port: added on the Group Input side only, it is NOT mirrored to
    /// the output side and NOT exposed as a wireable input on the Loop node (it's injected).
    #[test]
    fn loop_index_port_is_input_only_and_not_exposed() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("loop");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        let go = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_OUTPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        let out_ports_before = h.app.graph.node(go).unwrap().outputs().len();
        h.app
            .add_group_port(gi.0, octans_core::LOOP_INDEX_PORT, "octans.f64");
        // the output side was NOT given a matching `index` port (index is unpaired, input-only)
        assert_eq!(
            h.app.graph.node(go).unwrap().outputs().len(),
            out_ports_before,
            "the index port was not mirrored to the output side"
        );
        h.app.pop_level();
        assert!(
            h.app.compile_error.is_none(),
            "loop with an index port compiles"
        );
        let node = h.app.graph.node(NodeId(cid)).unwrap();
        let ins: Vec<&str> = node.inputs().iter().map(|p| p.name).collect();
        assert!(
            !ins.contains(&octans_core::LOOP_INDEX_PORT),
            "the index input is injected, not exposed on the loop node: {ins:?}"
        );
        // loop-through balance preserved: inputs (minus `count`) == outputs
        assert_eq!(
            node.inputs().len() - 1,
            node.outputs().len(),
            "loop-through in/out still matched"
        );
    }

    #[test]
    fn group_input_virtual_socket_adds_a_port_on_connect() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("group");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let gi = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        let before = h.app.graph.node(gi).unwrap().outputs().len();
        // An inner consumer with an input to drag the virtual socket onto.
        let log = h.app.add_node_from_catalog("octans.diag.log").unwrap();
        h.frame();
        let from = h.out_pin(gi.0, before); // the grey virtual OUTPUT (one row below the last)
        let to = h.in_pin(log.0, 0); // log's "value" input
        h.drag(Primary, from, to);
        let outs = h.app.graph.node(gi).unwrap().outputs();
        assert_eq!(
            outs.len(),
            before + 1,
            "wiring the grey socket materialised a new group input port"
        );
        let new_name = outs.last().unwrap().name.to_string();
        assert!(
            h.app
                .graph
                .edges()
                .any(|e| e.from == gi && e.from_port == new_name && e.to == log),
            "the new port is wired to the consumer it was dropped on"
        );
    }

    #[test]
    fn group_output_virtual_socket_adds_a_port_on_connect() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("group");
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        let go = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_OUTPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        let before = h.app.graph.node(go).unwrap().inputs().len();
        let val = h.app.add_node_from_catalog("octans.math.value").unwrap();
        h.frame();
        let from = h.out_pin(val.0, 0); // value's "value" output
        let to = h.in_pin(go.0, before); // the grey virtual INPUT
        h.drag(Primary, from, to);
        let ins = h.app.graph.node(go).unwrap().inputs();
        assert_eq!(
            ins.len(),
            before + 1,
            "wiring the grey socket materialised a new group output port"
        );
        let new_name = ins.last().unwrap().name.to_string();
        assert!(
            h.app
                .graph
                .edges()
                .any(|e| e.to == go && e.to_port == new_name && e.from == val),
            "the source feeds the new group output port"
        );
    }

    /// A composite placed inside another composite's body now SURVIVES exit + re-entry (was refused
    /// as un-representable). The nested loop's metadata round-trips through the parent BodySpec.
    #[test]
    fn nested_composite_survives_exit_and_reentry() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("group");
        let outer = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(outer);
        let before = live_nodes(&h);
        h.app.add_blank_zone("loop"); // nest a loop inside the group's body
        assert!(
            h.app.edit_error.is_none(),
            "nesting allowed: {:?}",
            h.app.edit_error
        );
        assert_eq!(live_nodes(&h), before + 1, "the nested loop node was added");
        // it's registered as a composite you can enter
        let nested = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id.0)
            .expect("a nested loop node exists");
        assert_eq!(
            h.app
                .composite_branches
                .get(&nested)
                .map(|i| i.kind.as_str()),
            Some("loop")
        );
        // exit to the top and back in — the nested loop is still there
        h.app.pop_level();
        assert!(
            h.app.compile_error.is_none(),
            "top graph compiles with a nested composite"
        );
        h.app.enter_composite(outer);
        assert_eq!(
            live_nodes(&h),
            before + 1,
            "the nested loop survived exit + re-entry (was total data loss before)"
        );
        assert!(
            h.app
                .graph
                .nodes()
                .any(|(_, n)| n.node_type() == "octans.core.loop"),
            "nested loop node present after re-entry"
        );
    }

    /// You can descend TWO levels: enter the outer composite, enter the nested one, edit it, and it
    /// all round-trips (exercises the recursive lowering factories).
    #[test]
    fn nested_composite_is_enterable_and_edits_persist() {
        let mut h = Harness::new(SceneKind::Blank);
        h.app.add_blank_zone("group");
        let outer = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(outer);
        h.app.add_blank_zone("loop");
        let nested = h
            .app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id.0)
            .unwrap();
        // descend into the nested loop and add a node in its body
        h.app.enter_composite(nested);
        assert_eq!(h.app.edit_stack.len(), 2, "two levels deep");
        assert!(h.app.edit_error.is_none(), "{:?}", h.app.edit_error);
        let inner_before = live_nodes(&h);
        h.app.add_node_from_catalog("octans.math.value").unwrap();
        assert_eq!(live_nodes(&h), inner_before + 1);
        // climb all the way out — nothing panics and the top graph still compiles
        h.app.pop_level();
        h.app.pop_level();
        assert!(h.app.edit_stack.is_empty(), "back at the top");
        assert!(
            h.app.compile_error.is_none(),
            "compiles with a 2-deep nesting"
        );
    }

    #[test]
    fn floating_node_is_a_warning_not_an_error() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        // threshold needs `image`; adding it unconnected must NOT break the graph.
        let thr = h.app.add_node_from_catalog("octans.std.threshold").unwrap();
        assert!(
            h.app.compile_error.is_none(),
            "a floating node with an unconnected input compiles (skips at runtime): {:?}",
            h.app.compile_error
        );
        // and it's part of the saved spec (nothing prunes floating nodes)
        let saved = h
            .app
            .graph
            .to_spec()
            .nodes
            .iter()
            .any(|n| n.type_id == "octans.std.threshold");
        assert!(saved, "the floating node is saved");
        let _ = thr;
    }

    #[test]
    fn disconnect_inside_a_group_does_not_move_body_nodes() {
        let mut h = Harness::new(SceneKind::Tracker);
        let cid = *h.app.composite_branches.keys().next().unwrap();
        h.app.enter_composite(cid);
        // snapshot body node positions
        let before: Vec<(usize, egui::Pos2)> = h
            .app
            .view
            .nodes
            .iter()
            .filter(|n| !n.dead)
            .map(|n| (n.id.0, h.app.layout.rects[n.id.0].min))
            .collect();
        // disconnect the first internal edge (if any)
        let target = h
            .app
            .graph
            .edges()
            .next()
            .map(|e| (e.to, e.to_port.to_string()));
        if let Some((to, port)) = target {
            h.app.disconnect_edit(to, &port);
        }
        for (id, p0) in before {
            assert!(
                (h.app.layout.rects[id].min - p0).length() < 0.5,
                "body node {id} moved after a disconnect ({p0:?} → {:?})",
                h.app.layout.rects[id].min
            );
        }
    }

    /// A Cut event (Ctrl+X) dissolves the selection, reconnecting its through-wire.
    #[test]
    fn cut_event_dissolves() {
        let mut h = Harness::new(SceneKind::Diagnostics);
        let (cam, thr, blobs) = (NodeId(0), NodeId(1), NodeId(2));
        h.app.selected = Some(thr);
        h.raw_event(Event::Cut);
        assert_eq!(
            h.app.graph.node(thr).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "Cut dissolved the threshold"
        );
        assert!(
            h.app.graph.has_edge(cam, "frame", blobs, "mask"),
            "dissolve healed the through-wire"
        );
    }
}
