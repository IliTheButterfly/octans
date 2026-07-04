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
        assert_eq!(h.app.selected, Some(NodeId(0)), "clicking a node selects it");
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
        let map = h.find("map").or_else(|| {
            h.app
                .composite_branches
                .keys()
                .next()
                .copied()
        });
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
        if h
            .app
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
