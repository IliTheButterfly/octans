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
