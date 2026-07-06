//! The custom canvas: draws node boxes, typed pins, bezier edges, with pan/zoom and per-tick state
//! colors. Read-only for now, but the `Sense` is drag-ready for the future editor.

use crate::layout::{PIN_ROW, TITLE_H};
use crate::{OctansApp, TickSnapshot};
use eframe::egui::{self, pos2, Align2, Color32, CornerRadius, FontId, Pos2, Stroke, StrokeKind};
use octans_core::NodeId;
use std::collections::{HashMap, HashSet};

/// Sentinel port name for the grey "virtual" socket on Group I/O nodes — the empty trailing socket
/// that, when wired, materialises a fresh port named after the other endpoint.
pub(crate) const VIRTUAL_PORT: &str = "";

/// The selector value that picks branch `i` of a composite, for the tab label. Integer branch
/// switches show the index; boolean switches show false/true; loops/maps/strategies have no
/// selector value (return `None`, so the tab shows just the branch name).
pub(crate) fn branch_select_label(kind: &str, i: usize, n: usize) -> Option<String> {
    match kind {
        "branch_switch" => Some(i.to_string()),
        "bool_switch" => Some(if i == 0 { "false" } else { "true" }.to_string()),
        _ => {
            let _ = n;
            None
        }
    }
}

fn node_fill(id: NodeId, last: &Option<TickSnapshot>) -> Color32 {
    if let Some(t) = last {
        if t.faulted.contains(&id) {
            return Color32::from_rgb(120, 40, 40);
        }
        if t.skipped.contains(&id) {
            return Color32::from_gray(46);
        }
    }
    Color32::from_rgb(46, 52, 64)
}

fn node_stroke(id: NodeId, last: &Option<TickSnapshot>) -> Stroke {
    if let Some(t) = last {
        if t.faulted.contains(&id) {
            return Stroke::new(2.0, Color32::from_rgb(240, 90, 90));
        }
    }
    Stroke::new(1.0, Color32::from_gray(90))
}

/// Edge tint by its *source* node's state: a faulted/skipped source produced no data, so the
/// edge that would carry it is dimmed — making fault/skip cascades visible at a glance.
fn edge_state_color(from: NodeId, last: &Option<TickSnapshot>) -> Option<Color32> {
    if let Some(t) = last {
        if t.faulted.contains(&from) {
            return Some(Color32::from_rgb(90, 45, 45));
        }
        if t.skipped.contains(&from) {
            return Some(Color32::from_gray(70));
        }
    }
    None
}

impl OctansApp {
    /// While a wire drag is active, the color for a candidate pin: bright green when dropping here
    /// would connect, dim grey when it wouldn't (Blender's live socket highlighting). `None` when
    /// no drag is active or this pin is on the wrong side (a drag from an output only lights inputs).
    fn pin_highlight(&self, node: NodeId, port: &str, is_input: bool) -> Option<Color32> {
        let (sn, sp, src_is_output) = self.drag_src.as_ref()?;
        // A drag from an OUTPUT seeks INPUTS; a drag from an INPUT seeks OUTPUTS.
        if *src_is_output != is_input {
            return None;
        }
        if *sn == node && sp == port {
            return None; // never highlight the pin being dragged from
        }
        // A grey virtual group socket adapts to whatever it meets, so any opposite-side pin is a
        // valid drop (either endpoint being virtual lights the other green).
        if sp == VIRTUAL_PORT || port == VIRTUAL_PORT {
            return Some(Color32::from_rgb(120, 230, 130));
        }
        let ok = if *src_is_output {
            self.graph.can_connect(*sn, sp, node, port).is_ok()
        } else {
            self.graph.can_connect(node, port, *sn, sp).is_ok()
        };
        Some(if ok {
            Color32::from_rgb(120, 230, 130)
        } else {
            Color32::from_gray(72)
        })
    }

    /// Where a node's pin rows start (containers reserve a tab strip under the title).
    fn pins_top(&self, id: usize) -> f32 {
        if self.containers.contains_key(&id) {
            TITLE_H + crate::containers::TAB_H
        } else {
            TITLE_H
        }
    }

    /// One frame of a keyboard grab (Blender's G): move the grabbed selection to follow the
    /// cursor, honoring X/Y axis locks and Ctrl grid-snap; a primary click or Enter commits the
    /// move as one undo step, Esc or a right click cancels it (restoring the start positions).
    fn tick_grab(&mut self, ui: &egui::Ui, resp: &egui::Response, origin: Pos2) {
        // Axis-lock toggles (X constrains to horizontal, Y to vertical; press again to free).
        let (kx, ky) = ui.input(|i| (i.key_pressed(egui::Key::X), i.key_pressed(egui::Key::Y)));
        if let Some(mm) = self.move_mode.as_mut() {
            if kx {
                mm.axis = if mm.axis == Some(true) {
                    None
                } else {
                    Some(true)
                };
            }
            if ky {
                mm.axis = if mm.axis == Some(false) {
                    None
                } else {
                    Some(false)
                };
            }
        }
        let (kenter, kesc, snap) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
                i.modifiers.command,
            )
        });
        let primary = ui.input(|i| i.pointer.primary_pressed());
        let secondary = ui.input(|i| i.pointer.secondary_pressed());
        let cursor = resp
            .hover_pos()
            .or_else(|| ui.input(|i| i.pointer.hover_pos()));
        let cursor_world =
            cursor.map(|p| ((p - origin - self.camera.pan) / self.camera.zoom).to_pos2());

        let Some((o, axis, members)) = self
            .move_mode
            .as_ref()
            .map(|m| (m.origin, m.axis, m.members.clone()))
        else {
            return;
        };

        // Cancel: put every member back where it started.
        if kesc || secondary {
            self.move_mode = None;
            for (id, before, _) in members {
                match before {
                    Some((x, y)) => {
                        self.manual_pos.insert(id, pos2(x, y));
                    }
                    None => {
                        self.manual_pos.remove(&id);
                    }
                }
            }
            self.relayout();
            return;
        }

        // Live move: offset each member by (cursor − grab origin), axis-locked, snapped on Ctrl.
        if let Some(cw) = cursor_world {
            let mut d = cw - o;
            match axis {
                Some(true) => d.y = 0.0,
                Some(false) => d.x = 0.0,
                None => {}
            }
            for (id, _before, start) in &members {
                let mut np = *start + d;
                if snap {
                    np = Self::snap_pos(np);
                }
                self.manual_pos.insert(*id, np);
                if let Some(r) = self.layout.rects.get(*id) {
                    let size = r.size();
                    self.layout.rects[*id] = egui::Rect::from_min_size(np, size);
                }
            }
        }

        // Commit: record each net displacement as one undo step.
        if kenter || primary {
            let moves: Vec<crate::history::EditAction> = members
                .iter()
                .filter_map(|&(id, before, _)| {
                    let after = self.layout.rects.get(id)?.min;
                    (before != Some((after.x, after.y))).then_some(
                        crate::history::EditAction::MoveNode {
                            id,
                            before,
                            after: (after.x, after.y),
                        },
                    )
                })
                .collect();
            self.move_mode = None;
            match moves.len() {
                0 => {}
                1 => self.push_edit(moves.into_iter().next().unwrap()),
                _ => self.push_edit(crate::history::EditAction::Compound(moves)),
            }
            self.relayout();
        }
    }

    pub(crate) fn canvas_ui(&mut self, ui: &mut egui::Ui) {
        let (resp, painter) =
            ui.allocate_painter(ui.available_size(), egui::Sense::click_and_drag());
        let origin = resp.rect.min;
        self.canvas_size = resp.rect.size();

        // Keyboard grab (Blender's G): while active, the selection follows the cursor and this
        // frame's clicks/drags commit or cancel it instead of panning/selecting.
        let grabbing = self.move_mode.is_some();
        if grabbing {
            self.tick_grab(ui, &resp, origin);
        }

        let shift = ui.input(|i| i.modifiers.shift);
        let ctrl = ui.input(|i| i.modifiers.command);
        let alt = ui.input(|i| i.modifiers.alt);
        let rmb_down = ui.input(|i| i.pointer.secondary_down());
        let lmb_down = ui.input(|i| i.pointer.primary_down());
        let cursor_world = resp
            .hover_pos()
            .or_else(|| ui.input(|i| i.pointer.hover_pos()))
            .map(|p| ((p - origin - self.camera.pan) / self.camera.zoom).to_pos2());

        // Node Wrangler lazy-connect: Alt+RMB drag from one node to another auto-wires them (no
        // aiming at sockets). Record the source node on press; the release is resolved at frame
        // end (once we know the node under the cursor), drawing a guide line meanwhile.
        if alt && rmb_down && self.lazy_connect.is_none() {
            self.lazy_connect = cursor_world.and_then(|w| self.node_at_world(w));
        }
        let resolve_lazy = self.lazy_connect.is_some() && !(alt && rmb_down);

        // Knife: Ctrl+RMB drag, OR press K then left-drag (K arms a knife stroke, Blender-style).
        // Accumulate the stroke here; it's drawn + resolved (cutting crossed wires) at frame end.
        let knifing = (ctrl && rmb_down) || (self.knife_arm && lmb_down);
        if knifing {
            if let Some(p) = resp
                .hover_pos()
                .or_else(|| ui.input(|i| i.pointer.hover_pos()))
            {
                if self.cut_stroke.last() != Some(&p) {
                    self.cut_stroke.push(p);
                }
            }
        }
        let resolve_cut = !self.cut_stroke.is_empty() && !knifing;

        // Background drag: Shift-drag EXTENDS the selection, a B-armed drag REPLACES it (rubber-band
        // box-select); a plain drag pans (Blender uses MMB to pan, but Octans kept LMB pan — Shift
        // or the B key frees box-select without stealing pan). Ctrl during a Shift-box REMOVES.
        // A grab or an armed knife owns the drag instead.
        // Pan / box-select / node-drag are PRIMARY-button gestures. egui marks a widget "dragged"
        // on ANY button press, so without this guard a Ctrl+RMB (knife) or Alt+RMB (lazy-connect)
        // drag would also pan the canvas — the "drag takes over" bug.
        let prim = egui::PointerButton::Primary;
        let drag_free = !grabbing && !self.knife_arm;
        if drag_free && resp.drag_started_by(prim) && (shift || self.box_arm) {
            self.box_sel = resp.interact_pointer_pos();
            self.box_replace = self.box_arm && !shift; // B-armed plain drag replaces
            self.box_arm = false;
        }
        if self.box_sel.is_some() {
            if resp.drag_stopped() {
                if let (Some(a), Some(b)) = (
                    self.box_sel,
                    resp.interact_pointer_pos().or(resp.hover_pos()),
                ) {
                    // Screen rect → world rect; select every node whose box intersects it.
                    let to_world =
                        |p: Pos2| ((p - origin - self.camera.pan) / self.camera.zoom).to_pos2();
                    let sel_rect = egui::Rect::from_two_pos(to_world(a), to_world(b));
                    if self.box_replace {
                        self.sel_set.clear();
                    }
                    let subtract = ctrl && !self.box_replace;
                    for vn in &self.view.nodes {
                        if vn.dead {
                            continue;
                        }
                        if sel_rect.intersects(self.layout.rects[vn.id.0]) {
                            if subtract {
                                self.sel_set.remove(&vn.id.0);
                            } else {
                                self.sel_set.insert(vn.id.0);
                            }
                        }
                    }
                    self.selected = None;
                }
                self.box_sel = None;
                self.box_replace = false;
            }
        } else if drag_free && resp.dragged_by(prim) {
            self.camera.pan += resp.drag_delta();
        }
        let box_rect = if let (Some(a), true) = (self.box_sel, resp.dragged_by(prim)) {
            resp.interact_pointer_pos()
                .map(|b| egui::Rect::from_two_pos(a, b))
        } else {
            None
        };
        // Zoom on scroll, centered on the cursor.
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll != 0.0 {
            if let Some(ptr) = resp.hover_pos() {
                let old = self.camera.zoom;
                let new = (old * (1.0 + scroll * 0.001)).clamp(0.2, 4.0);
                let w = (ptr - origin - self.camera.pan) / old;
                self.camera.pan = (ptr - origin) - w * new;
                self.camera.zoom = new;
            }
        }

        // Shift+A (Blender's add menu) over the canvas always opens the add-menu at the cursor.
        // A plain right-click is resolved LATER (once pin positions exist): on a wire it opens the
        // link menu, in empty space the add-menu. (Ctrl+RMB is the knife, Alt+RMB lazy-connect.)
        let shift_a = ui.input(|i| i.modifiers.shift && i.key_pressed(egui::Key::A));
        let secondary_click_at = (resp.secondary_clicked() && !ctrl && !alt)
            .then(|| {
                resp.hover_pos()
                    .or_else(|| ui.input(|i| i.pointer.hover_pos()))
            })
            .flatten();
        if shift_a && resp.hovered() {
            if let Some(ptr) = resp
                .hover_pos()
                .or_else(|| ui.input(|i| i.pointer.hover_pos()))
            {
                let world = ((ptr - origin - self.camera.pan) / self.camera.zoom).to_pos2();
                self.add_menu_at = Some((ptr, world));
                self.add_menu_filter.clear();
                self.last_cursor_world = world;
            }
        }
        // Track the hovered world position so Ctrl+V pastes under the cursor.
        if let Some(ptr) = resp.hover_pos() {
            self.last_cursor_world =
                ((ptr - origin - self.camera.pan) / self.camera.zoom).to_pos2();
        }
        // Esc: close the add-menu, clear the selection, or (if nothing to dismiss and we're
        // inside a group) climb out one level. (A grab consumes its own Esc in tick_grab.)
        if !grabbing && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.box_arm || self.knife_arm {
                self.box_arm = false;
                self.knife_arm = false;
            } else if self.wire_menu.is_some() {
                self.wire_menu = None;
            } else if self.add_menu_at.is_some() {
                self.add_menu_at = None;
                self.pending_wire = None; // don't leak a link-drag into the next add
            } else if self.body_sel.is_some() {
                self.body_sel = None;
                self.body_param_edit = None;
            } else if self.selected.is_some() || !self.sel_set.is_empty() {
                self.selected = None;
                self.sel_set.clear();
            } else if !self.edit_stack.is_empty() {
                self.pop_level();
            }
        }

        painter.rect_filled(resp.rect, CornerRadius::ZERO, Color32::from_gray(23));
        crate::theme::grid(
            &painter,
            resp.rect,
            origin,
            self.camera.pan,
            self.camera.zoom,
        );

        let zoom = self.camera.zoom;
        let cam = self.camera;

        // Critical path (longest-latency dependency chain) — computed once measurements exist.
        let (crit_nodes, crit_edges) = if self.show_critical_path && self.tick_count > 0 {
            let lat = self.latencies();
            let path = crate::schedule::critical_path(&self.view, &self.layout.levels, &lat);
            let nodes: HashSet<usize> = path.iter().map(|n| n.0).collect();
            let edges: HashSet<(usize, usize)> =
                path.windows(2).map(|w| (w[0].0, w[1].0)).collect();
            (nodes, edges)
        } else {
            (HashSet::new(), HashSet::new())
        };
        let gold = Color32::from_rgb(232, 194, 64);

        // Pin screen positions, keyed by (node index, port name).
        let mut out_pin: HashMap<(usize, String), Pos2> = HashMap::new();
        let mut in_pin: HashMap<(usize, String), Pos2> = HashMap::new();
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let r = self.layout.rects[vn.id.0];
            // A reroute is a small dot: its `in` pin sits on the left edge and `out` on the right,
            // leaving the CENTRE free to grab-and-move the node (dragging a pin makes a wire,
            // dragging the body moves it — Blender's reroute).
            if vn.label == "octans.core.reroute" {
                let y = r.center().y;
                if let Some(p) = vn.inputs.first() {
                    in_pin.insert(
                        (vn.id.0, p.name.clone()),
                        cam.to_screen(pos2(r.left(), y), origin),
                    );
                }
                if let Some(p) = vn.outputs.first() {
                    out_pin.insert(
                        (vn.id.0, p.name.clone()),
                        cam.to_screen(pos2(r.right(), y), origin),
                    );
                }
                continue;
            }
            // Collapsed plain nodes converge all sockets to the header edges (Blender's H).
            let collapsed = self.node_collapsed.contains(&vn.id.0);
            let mid = r.top() + TITLE_H * 0.5;
            // Group I/O nodes expose only their outward side (a Group Input's outputs, a Group
            // Output's inputs); the other side is the engine's injection/read seam, not wireable.
            let hide_inputs = vn.label == octans_core::GROUP_INPUT_TYPE;
            let hide_outputs = vn.label == octans_core::GROUP_OUTPUT_TYPE;
            // Collapsed nodes stack sockets in a tight fan near the header (distinct points so
            // wire-drop still resolves to a specific socket), instead of all at one spot.
            for (j, p) in vn.inputs.iter().enumerate() {
                if hide_inputs {
                    break;
                }
                let wy = if collapsed {
                    mid + (j as f32 - (vn.inputs.len() as f32 - 1.0) * 0.5) * 3.0
                } else {
                    r.top() + self.pins_top(vn.id.0) + (j as f32 + 0.5) * PIN_ROW
                };
                in_pin.insert(
                    (vn.id.0, p.name.clone()),
                    cam.to_screen(pos2(r.left(), wy), origin),
                );
            }
            for (j, p) in vn.outputs.iter().enumerate() {
                if hide_outputs {
                    break;
                }
                let wy = if collapsed {
                    mid + (j as f32 - (vn.outputs.len() as f32 - 1.0) * 0.5) * 3.0
                } else {
                    r.top() + self.pins_top(vn.id.0) + (j as f32 + 0.5) * PIN_ROW
                };
                out_pin.insert(
                    (vn.id.0, p.name.clone()),
                    cam.to_screen(pos2(r.right(), wy), origin),
                );
            }
            // Grey virtual socket at the bottom of a Group I/O node (exposed side only): a Group
            // Input gets a trailing output pin, a Group Output a trailing input pin. Wiring from/to
            // it adds a new port (handled in the drag-stop resolution below).
            if !collapsed && hide_inputs {
                let wy =
                    r.top() + self.pins_top(vn.id.0) + (vn.outputs.len() as f32 + 0.5) * PIN_ROW;
                out_pin.insert(
                    (vn.id.0, VIRTUAL_PORT.to_string()),
                    cam.to_screen(pos2(r.right(), wy), origin),
                );
            }
            if !collapsed && hide_outputs {
                let wy =
                    r.top() + self.pins_top(vn.id.0) + (vn.inputs.len() as f32 + 0.5) * PIN_ROW;
                in_pin.insert(
                    (vn.id.0, VIRTUAL_PORT.to_string()),
                    cam.to_screen(pos2(r.left(), wy), origin),
                );
            }
        }

        // Resolve a plain right-click now that pin positions exist: on a wire → the link context
        // menu; otherwise → the add-menu (Blender opens Add in empty space, a link menu on a noodle).
        if let Some(ptr) = secondary_click_at {
            let world = ((ptr - origin - self.camera.pan) / self.camera.zoom).to_pos2();
            self.last_cursor_world = world;
            match self.wire_at(ptr, &out_pin, &in_pin, zoom) {
                Some((f, fp, t, tp)) => {
                    self.wire_menu = Some((ptr, world, f, fp, t, tp));
                    self.add_menu_at = None;
                }
                None => {
                    self.add_menu_at = Some((ptr, world));
                    self.add_menu_filter.clear();
                }
            }
        }

        // Group frames (behind everything): a labeled box around each template instantiation's
        // surviving members — the "you can see the groups" layer. The tint goes on the MEMBER
        // nodes themselves (below, in the node loop), NOT on the whole bounding rect — so an
        // unrelated node that merely floats over the frame doesn't get painted as if it belonged.
        // The header strip is a drag handle: grab it to move the whole zone (all members).
        let mut frame_members: HashSet<usize> = HashSet::new();
        let mut frame_headers: Vec<(String, egui::Rect, Vec<usize>)> = Vec::new();
        for (name, members) in &self.group_frames {
            let mut bounds: Option<egui::Rect> = None;
            let mut live: Vec<usize> = Vec::new();
            for &m in members {
                if self.view.nodes.get(m).map(|n| n.dead).unwrap_or(true) {
                    continue;
                }
                live.push(m);
                frame_members.insert(m);
                let r = self.layout.rects[m];
                bounds = Some(bounds.map_or(r, |b| b.union(r)));
            }
            let Some(b) = bounds else { continue };
            let r = cam.to_screen_rect(b.expand(14.0), origin);
            painter.rect_stroke(
                r,
                CornerRadius::same(8),
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 160, 220, 90)),
                StrokeKind::Inside,
            );
            // Header strip above the members (Blender's frame title bar) — the grab handle.
            let hdr_h = (16.0 * zoom).max(11.0);
            let hdr = egui::Rect::from_min_size(
                r.min - egui::vec2(0.0, hdr_h),
                egui::vec2(r.width(), hdr_h),
            );
            painter.rect_filled(
                hdr,
                CornerRadius::same(4),
                Color32::from_rgba_unmultiplied(70, 100, 155, 120),
            );
            painter.text(
                hdr.min + egui::vec2(6.0, 1.0),
                Align2::LEFT_TOP,
                format!("⬛ {name}"),
                FontId::monospace((10.0 * zoom).max(7.0)),
                Color32::from_rgba_unmultiplied(200, 220, 250, 230),
            );
            frame_headers.push((name.clone(), hdr, live));
        }

        // Feedback (z⁻¹) arcs: writer → reader, dashed purple — the loop you can see.
        for (reader, writer, _ty) in self.graph.feedbacks() {
            let (Some(rn), Some(wn)) =
                (self.view.nodes.get(reader.0), self.view.nodes.get(writer.0))
            else {
                continue;
            };
            if rn.dead || wn.dead {
                continue;
            }
            let a = cam.to_screen(self.layout.rects[writer.0].right_center(), origin);
            let b = cam.to_screen(self.layout.rects[reader.0].left_center(), origin);
            let purple = Color32::from_rgb(190, 130, 235);
            let mid = egui::pos2((a.x + b.x) / 2.0, a.y.min(b.y) - 40.0 * zoom);
            // two dashed segments via the raised midpoint — an unmistakable "loops back" arc
            painter.add(egui::Shape::dashed_line(
                &[a, mid, b],
                Stroke::new(1.5, purple),
                6.0,
                4.0,
            ));
            painter.text(
                mid,
                Align2::CENTER_BOTTOM,
                "z⁻¹",
                FontId::monospace((10.0 * zoom).max(7.0)),
                purple,
            );
        }

        // Edges first (under the nodes).
        for e in &self.view.edges {
            if let (Some(&p0), Some(&p1)) = (
                out_pin.get(&(e.from.0, e.from_port.clone())),
                in_pin.get(&(e.to.0, e.to_port.clone())),
            ) {
                let on_crit = crit_edges.contains(&(e.from.0, e.to.0));
                let stroke = if on_crit {
                    Stroke::new(3.0, gold)
                } else {
                    let ty_col = self
                        .view
                        .nodes
                        .get(e.from.0)
                        .and_then(|n| n.outputs.iter().find(|p| p.name == e.from_port))
                        .map(|p| value_color(p.ty_id))
                        .unwrap_or(Color32::from_gray(110));
                    Stroke::new(
                        1.5,
                        edge_state_color(e.from, &self.last_tick).unwrap_or(ty_col),
                    )
                };
                let bez = egui::epaint::CubicBezierShape::from_points_stroke(
                    edge_control_points(p0, p1, zoom),
                    false,
                    Color32::TRANSPARENT,
                    stroke,
                );
                painter.add(bez);
            }
        }

        // Latency overlay normalization (only when an engine is compiled).
        let max_last = match (self.show_latency_overlay, self.engine.as_ref()) {
            (true, Some(e)) => e
                .profile()
                .iter()
                .map(|(_, s)| s.last.as_secs_f64())
                .fold(0.0_f64, f64::max)
                .max(1e-9),
            _ => 0.0,
        };
        let overlay = self.show_latency_overlay && self.engine.is_some();

        // Nodes on top.
        let pin_font = FontId::monospace((10.0 * zoom).max(6.0));
        let title_font = FontId::monospace((12.0 * zoom).max(7.0));
        let mut clicked: Option<NodeId> = None;
        let mut expand: Option<usize> = None;
        let mut tab_click: Option<(usize, usize)> = None;
        let mut collapse_click: Option<usize> = None;
        let mut body_click: Option<(usize, usize, usize)> = None;
        // Clickable body-node rects inside containers — interacted AFTER the node loop so they
        // win the pointer over the parent container node (egui: later interact wins overlap).
        let mut body_hits: Vec<(usize, usize, usize, egui::Rect, String, String)> = Vec::new();
        // Clickable branch/loop tab rects `(node, tab idx, screen rect)` — hit-tested in the
        // container's click handler, since the container's own box interact sits on top of them.
        let mut tab_hits: Vec<(usize, usize, egui::Rect)> = Vec::new();
        let mut drag: Option<(NodeId, egui::Vec2)> = None;
        let mut drag_started: Option<NodeId> = None;
        let mut drag_stopped: Option<NodeId> = None;
        // F2 inline rename: the screen-space header rect of the node being renamed (drawn after
        // the loop so `self` is freely mutable). Double-clicking a plain node's title arms it too.
        let mut rename_header: Option<egui::Rect> = None;
        let mut dbl_rename: Option<usize> = None;
        let mut inline_edits: Vec<(NodeId, String, &'static str, crate::inspector::SocketVal)> =
            Vec::new();
        // On-node value edits `(node, field, new json)` — Blender-style editable values shown on
        // the node body (threshold, radius, …), applied after the loop.
        let mut param_edits: Vec<(usize, String, serde_json::Value)> = Vec::new();
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let wr = self.layout.rects[vn.id.0];
            let r = cam.to_screen_rect(wr, origin);

            // Reroute: a small Blender-style dot (colored by its type) with the wire passing
            // through its centre — no box, title, or labels. Still selectable/draggable.
            if vn.label == "octans.core.reroute" {
                let c = r.center();
                let col = vn
                    .outputs
                    .first()
                    .map(|p| value_color(p.ty_id))
                    .unwrap_or(Color32::from_gray(170));
                let rad = (5.0 * zoom).max(3.0);
                // Stubs linking the left/right edge pins through the dot, so the wire reads as
                // passing straight through (the pins live at the edges to keep the centre grabbable).
                let (lft, rgt) = (pos2(r.left(), c.y), pos2(r.right(), c.y));
                painter.line_segment([lft, c], Stroke::new(1.5, col));
                painter.line_segment([c, rgt], Stroke::new(1.5, col));
                if self.selected == Some(vn.id) || self.sel_set.contains(&vn.id.0) {
                    painter.circle_stroke(c, rad + 2.5, Stroke::new(2.0, crate::theme::ACCENT));
                }
                painter.circle_filled(c, rad, col);
                painter.circle_stroke(c, rad, Stroke::new(1.0, Color32::from_gray(25)));
                let resp = ui.interact(
                    r,
                    egui::Id::new(("node", vn.id.0)),
                    egui::Sense::click_and_drag(),
                );
                if resp.drag_started() {
                    drag_started = Some(vn.id);
                }
                if resp.dragged() {
                    drag = Some((vn.id, resp.drag_delta()));
                }
                if resp.drag_stopped() {
                    drag_stopped = Some(vn.id);
                }
                if resp.clicked() {
                    clicked = Some(vn.id);
                }
                resp.on_hover_text("reroute — drag a wire through to keep the graph tidy");
                continue;
            }

            let muted = self.graph.is_muted(vn.id);
            let radius = CornerRadius::same(6);
            // Soft drop shadow (Blender nodes float above the grid).
            painter.rect_filled(
                r.translate(egui::vec2(0.0, 3.0)).expand(1.0),
                radius,
                Color32::from_rgba_unmultiplied(0, 0, 0, 70),
            );
            painter.rect_filled(r, radius, node_fill(vn.id, &self.last_tick));
            // Zone membership: a slight overlay marks nodes that belong to a group frame (only
            // real members — a node that merely overlaps the frame's bounds is left untinted).
            if frame_members.contains(&vn.id.0) {
                painter.rect_filled(r, radius, Color32::from_rgba_unmultiplied(90, 130, 200, 30));
            }
            let stroke = if crit_nodes.contains(&vn.id.0) {
                Stroke::new(2.5, gold)
            } else {
                node_stroke(vn.id, &self.last_tick)
            };
            painter.rect_stroke(r, radius, stroke, StrokeKind::Inside);
            // Muted: dim overlay + a dashed diagonal "bypass" slash across the body.
            if muted {
                painter.rect_filled(
                    r,
                    CornerRadius::same(4),
                    Color32::from_rgba_unmultiplied(20, 20, 24, 150),
                );
                painter.add(egui::Shape::dashed_line(
                    &[r.left_bottom(), r.right_top()],
                    Stroke::new(1.5, Color32::from_rgb(200, 170, 90)),
                    5.0,
                    4.0,
                ));
            }
            if self.selected == Some(vn.id) {
                painter.rect_stroke(
                    r.expand(2.0),
                    CornerRadius::same(5),
                    Stroke::new(2.0, Color32::from_rgb(110, 170, 240)),
                    StrokeKind::Outside,
                );
            } else if self.sel_set.contains(&vn.id.0) {
                painter.rect_stroke(
                    r.expand(2.0),
                    CornerRadius::same(5),
                    Stroke::new(2.0, Color32::from_rgb(90, 200, 190)),
                    StrokeKind::Outside,
                );
            }

            // The node's move/select interact is registered HERE — before the pins, on-node value
            // fields, and composite buttons — so those later widgets sit ON TOP and win the pointer
            // over their own little areas (egui gives a tie to the last-registered widget). Register
            // it after the fields and the node would swallow every click meant for a value field.
            let resp = ui.interact(
                r,
                egui::Id::new(("node", vn.id.0)),
                egui::Sense::click_and_drag(),
            );

            // Blender-style header: the title strip fills with the category color.
            let header = egui::Rect::from_min_max(
                r.min,
                pos2(r.max.x, (r.min.y + TITLE_H * zoom).min(r.max.y)),
            );
            let cat = vn.label.split('.').nth(1).unwrap_or("misc");
            // A user color tag overrides the category color for the header.
            let header_col = self
                .node_colors
                .get(&vn.id.0)
                .map(|[r, g, b]| Color32::from_rgb(*r, *g, *b))
                .unwrap_or_else(|| category_color(cat));
            painter.rect_filled(
                header,
                CornerRadius {
                    nw: 6,
                    ne: 6,
                    sw: 0,
                    se: 0,
                },
                header_col,
            );

            let faulted = self
                .last_tick
                .as_ref()
                .is_some_and(|t| t.faulted.contains(&vn.id));
            let title = self
                .node_labels
                .get(&vn.id.0)
                .map(|s| s.as_str())
                .unwrap_or_else(|| short(&vn.label));
            // While this node is being renamed (F2), leave the title cell blank — the floating
            // TextEdit is drawn over the header after the loop.
            if self.rename_active.as_ref().map(|(id, _)| *id) == Some(vn.id.0) {
                rename_header = Some(header);
            } else {
                painter.text(
                    cam.to_screen(pos2(wr.left() + 6.0, wr.top() + 3.0), origin),
                    Align2::LEFT_TOP,
                    format!(
                        "{}{}{} #{}",
                        if faulted { "⚠ " } else { "" },
                        if muted { "🔇 " } else { "" },
                        title,
                        vn.id.0
                    ),
                    title_font.clone(),
                    Color32::from_gray(235),
                );
            }

            // Composite CONTAINER: tab strip under the title + the branch body drawn inside.
            if let Some(cd) = self.containers.get(&vn.id.0) {
                let live = self.live_branch(vn.id.0);
                let tab_font = FontId::monospace((10.0 * zoom).max(7.0));
                let tab_h_s = (crate::containers::TAB_H * zoom - 4.0).max(10.0);
                // A distinct strip directly under the title holds the branch tabs (Blender's
                // node header tabs) — one tab per case/branch, so branch switches read clearly.
                let strip = egui::Rect::from_min_max(
                    cam.to_screen(pos2(wr.left(), wr.top() + TITLE_H), origin),
                    cam.to_screen(
                        pos2(wr.right(), wr.top() + TITLE_H + crate::containers::TAB_H),
                        origin,
                    ),
                );
                painter.rect_filled(strip, CornerRadius::same(0), Color32::from_gray(38));
                let mut tx = cam.to_screen(pos2(wr.left() + 6.0, wr.top() + TITLE_H + 2.0), origin);
                for i in 0..cd.branches.len() {
                    let name = cd.labels.get(i).map(|s| s.as_str()).unwrap_or("");
                    // Tab reads "<select value>: <name>" — the selector value that picks this
                    // case. Boolean switches label 0/1 as false/true; loops/maps have no selector.
                    // An un-named case shows just its selector value (e.g. `0`, `true`).
                    let base = match (branch_select_label(&cd.kind, i, cd.branches.len()), name) {
                        (Some(sel), "") => sel,
                        (Some(sel), nm) => format!("{sel}: {nm}"),
                        (None, "") => format!("case {i}"),
                        (None, nm) => nm.to_string(),
                    };
                    let label = if live == Some(i) {
                        format!("● {base}")
                    } else {
                        base
                    };
                    let color = if cd.tab == i {
                        Color32::from_gray(235)
                    } else {
                        Color32::from_gray(140)
                    };
                    let galley = painter.layout_no_wrap(label, tab_font.clone(), color);
                    let trect =
                        egui::Rect::from_min_size(tx, egui::vec2(galley.size().x + 10.0, tab_h_s));
                    if cd.tab == i {
                        painter.rect_filled(trect, CornerRadius::same(3), Color32::from_gray(58));
                    }
                    painter.galley(
                        trect.min + egui::vec2(5.0, (trect.height() - galley.size().y) * 0.5),
                        galley,
                        color,
                    );
                    tab_hits.push((vn.id.0, i, trect));
                    tx.x = trect.right() + 4.0;
                }
                if cd.kind == "loop" {
                    painter.text(
                        pos2(tx.x + 4.0, tx.y + tab_h_s * 0.5),
                        Align2::LEFT_CENTER,
                        format!("× {}", cd.count),
                        tab_font.clone(),
                        Color32::from_gray(170),
                    );
                }

                match cd.template.as_ref().and_then(|n| self.body_cache.get(n)) {
                    Some(bc) => {
                        let bo = wr.min + cd.body_off;
                        let s = cd.scale;
                        let map = |p: egui::Pos2| -> egui::Pos2 {
                            cam.to_screen(bo + (p - bc.bounds.min) * s, origin)
                        };
                        let back = egui::Rect::from_min_max(map(bc.bounds.min), map(bc.bounds.max))
                            .expand(6.0 * zoom);
                        painter.rect_filled(back, CornerRadius::same(4), Color32::from_gray(24));

                        // Blender-style boundary boxes: the zone's values enter through the
                        // left box and leave through the right one.
                        let kind_word = match cd.kind.as_str() {
                            "loop" => "loop",
                            "map" => "lane",
                            "branch_switch" => "case",
                            "bool_switch" => "case",
                            "strategy" => "variant",
                            _ => "zone",
                        };
                        let bfont = FontId::monospace((9.0 * s * zoom).max(6.0));
                        let row_y = |bx: &egui::Rect, j: usize| -> f32 {
                            bx.top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW
                        };
                        let port_row = |ports: &[crate::model::PortInfo], port: &str| -> usize {
                            ports.iter().position(|p| p.name == port).unwrap_or(0)
                        };
                        // through-edges first (under everything)
                        for (j, (_, node, port)) in bc.inputs.iter().enumerate() {
                            let jrow = port_row(&bc.view.nodes[*node].inputs, port);
                            let from = map(pos2(bc.in_box.right(), row_y(&bc.in_box, j)));
                            let to = map(pos2(
                                bc.lay.rects[*node].left(),
                                bc.lay.rects[*node].top() + TITLE_H + (jrow as f32 + 0.5) * PIN_ROW,
                            ));
                            let col = bc.view.nodes[*node]
                                .inputs
                                .get(jrow)
                                .map(|p| value_color(p.ty_id))
                                .unwrap_or(Color32::from_gray(120));
                            painter.line_segment([from, to], Stroke::new(1.0, col));
                        }
                        for (j, (_, node, port)) in bc.outputs.iter().enumerate() {
                            let jrow = port_row(&bc.view.nodes[*node].outputs, port);
                            let from = map(pos2(
                                bc.lay.rects[*node].right(),
                                bc.lay.rects[*node].top() + TITLE_H + (jrow as f32 + 0.5) * PIN_ROW,
                            ));
                            let to = map(pos2(bc.out_box.left(), row_y(&bc.out_box, j)));
                            let col = bc.view.nodes[*node]
                                .outputs
                                .get(jrow)
                                .map(|p| value_color(p.ty_id))
                                .unwrap_or(Color32::from_gray(120));
                            painter.line_segment([from, to], Stroke::new(1.0, col));
                        }
                        // the two boundary boxes
                        for (bx, title, rows, is_in) in [
                            (&bc.in_box, format!("⇥ {kind_word} in"), &bc.inputs, true),
                            (
                                &bc.out_box,
                                format!("{kind_word} out ⇤"),
                                &bc.outputs,
                                false,
                            ),
                        ] {
                            let br = egui::Rect::from_min_max(map(bx.min), map(bx.max));
                            painter.rect_filled(
                                br,
                                CornerRadius::same(3),
                                Color32::from_rgb(44, 58, 58),
                            );
                            painter.rect_stroke(
                                br,
                                CornerRadius::same(3),
                                Stroke::new(1.0, Color32::from_rgb(80, 128, 128)),
                                StrokeKind::Inside,
                            );
                            painter.text(
                                br.min + egui::vec2(4.0, 2.0),
                                Align2::LEFT_TOP,
                                title,
                                bfont.clone(),
                                Color32::from_gray(210),
                            );
                            for (j, (bname, node, port)) in rows.iter().enumerate() {
                                let y = row_y(bx, j);
                                let (px, ports) = if is_in {
                                    (bx.right(), &bc.view.nodes[*node].inputs)
                                } else {
                                    (bx.left(), &bc.view.nodes[*node].outputs)
                                };
                                let col = ports
                                    .iter()
                                    .find(|p| p.name == *port)
                                    .map(|p| value_color(p.ty_id))
                                    .unwrap_or(Color32::from_gray(150));
                                painter.circle_filled(
                                    map(pos2(px, y)),
                                    (2.5 * s * zoom).max(1.5),
                                    col,
                                );
                                let (tx, align) = if is_in {
                                    (bx.right() - 5.0, Align2::RIGHT_CENTER)
                                } else {
                                    (bx.left() + 5.0, Align2::LEFT_CENTER)
                                };
                                painter.text(
                                    map(pos2(tx, y)),
                                    align,
                                    bname,
                                    bfont.clone(),
                                    Color32::from_gray(185),
                                );
                            }
                        }
                        for e in &bc.view.edges {
                            painter.line_segment(
                                [
                                    map(bc.lay.rects[e.from.0].right_center()),
                                    map(bc.lay.rects[e.to.0].left_center()),
                                ],
                                Stroke::new(
                                    1.0,
                                    bc.view
                                        .nodes
                                        .get(e.from.0)
                                        .and_then(|n| {
                                            n.outputs.iter().find(|p| p.name == e.from_port)
                                        })
                                        .map(|p| value_color(p.ty_id))
                                        .unwrap_or(Color32::from_gray(120)),
                                ),
                            );
                        }
                        let body_font = FontId::monospace((10.0 * s * zoom).max(6.0));
                        for (i, bn) in bc.view.nodes.iter().enumerate() {
                            let br = egui::Rect::from_min_max(
                                map(bc.lay.rects[i].min),
                                map(bc.lay.rects[i].max),
                            );
                            painter.rect_filled(
                                br,
                                CornerRadius::same(3),
                                Color32::from_rgb(50, 56, 68),
                            );
                            let bcat = bn.label.split('.').nth(1).unwrap_or("misc");
                            painter.rect_filled(
                                egui::Rect::from_min_max(
                                    br.min,
                                    pos2(br.max.x, (br.min.y + 3.0 * zoom).min(br.max.y)),
                                ),
                                CornerRadius::same(3),
                                category_color(bcat),
                            );
                            let is_body_sel = self.body_sel == Some((vn.id.0, cd.tab, i));
                            painter.rect_stroke(
                                br,
                                CornerRadius::same(3),
                                if is_body_sel {
                                    Stroke::new(2.0, Color32::from_rgb(110, 170, 240))
                                } else {
                                    Stroke::new(1.0, Color32::from_gray(90))
                                },
                                StrokeKind::Inside,
                            );
                            painter.text(
                                br.min + egui::vec2(4.0, 2.0),
                                Align2::LEFT_TOP,
                                short(&bn.label),
                                body_font.clone(),
                                Color32::from_gray(215),
                            );
                            for (j, pp) in bn.inputs.iter().enumerate() {
                                let py =
                                    bc.lay.rects[i].top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW;
                                painter.circle_filled(
                                    map(pos2(bc.lay.rects[i].left(), py)),
                                    (2.5 * s * zoom).max(1.5),
                                    value_color(pp.ty_id),
                                );
                            }
                            for (j, pp) in bn.outputs.iter().enumerate() {
                                let py =
                                    bc.lay.rects[i].top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW;
                                painter.circle_filled(
                                    map(pos2(bc.lay.rects[i].right(), py)),
                                    (2.5 * s * zoom).max(1.5),
                                    value_color(pp.ty_id),
                                );
                            }
                            // Defer the interact: register it after the node loop so the parent
                            // container node doesn't steal the click.
                            body_hits.push((
                                vn.id.0,
                                cd.tab,
                                i,
                                br,
                                bn.label.clone(),
                                cd.branches[cd.tab].clone(),
                            ));
                        }
                    }
                    None => {
                        painter.text(
                            cam.to_screen(bo_missing(wr, cd.body_off), origin),
                            Align2::LEFT_TOP,
                            "⚠ template no longer exists",
                            FontId::monospace((10.0 * zoom).max(7.0)),
                            Color32::from_rgb(230, 170, 70),
                        );
                    }
                }
            }

            // A collapsed node draws only its header; connected sockets become small nubs on the
            // header edges (drawn below), unconnected ones are hidden.
            let collapsed = self.node_collapsed.contains(&vn.id.0);
            if collapsed {
                let mid = cam.to_screen(pos2(wr.left(), wr.top() + TITLE_H * 0.5), origin);
                for p in &vn.inputs {
                    if self
                        .view
                        .edges
                        .iter()
                        .any(|e| e.to == vn.id && e.to_port == p.name)
                    {
                        painter.circle_filled(
                            egui::pos2(mid.x, mid.y),
                            3.0 * zoom,
                            value_color(p.ty_id),
                        );
                    }
                }
                let midr = cam.to_screen(pos2(wr.right(), wr.top() + TITLE_H * 0.5), origin);
                for p in &vn.outputs {
                    if self
                        .view
                        .edges
                        .iter()
                        .any(|e| e.from == vn.id && e.from_port == p.name)
                    {
                        painter.circle_filled(midr, 3.0 * zoom, value_color(p.ty_id));
                    }
                }
            }
            // Group I/O nodes only draw their outward side (see the pin-map loop).
            let hide_inputs = vn.label == octans_core::GROUP_INPUT_TYPE;
            let hide_outputs = vn.label == octans_core::GROUP_OUTPUT_TYPE;
            for (j, p) in vn.inputs.iter().enumerate() {
                if collapsed || hide_inputs {
                    break;
                }
                let wy = wr.top() + self.pins_top(vn.id.0) + (j as f32 + 0.5) * PIN_ROW;
                let pin = cam.to_screen(pos2(wr.left(), wy), origin);
                let hl = self.pin_highlight(vn.id, &p.name, true);
                painter.circle_filled(
                    pin,
                    if hl.is_some() { 5.0 } else { 3.5 } * zoom,
                    hl.unwrap_or_else(|| value_color(p.ty_id)),
                );
                let wired = self
                    .view
                    .edges
                    .iter()
                    .any(|e| e.to == vn.id && e.to_port == p.name);
                // Unconnected primitive sockets get an INLINE editor (Blender edits the constant
                // at the point of use); everything else shows a label. Gated on zoom so the
                // widget stays legible.
                // Containers render a read-only body PREVIEW; an inline editor there would both
                // be meaningless and (via egui's "help hit the small widget" rule) steal drags
                // meant for moving the container. Edit those on the composite's own inputs.
                let inline = !wired
                    && zoom >= 0.6
                    && !self.containers.contains_key(&vn.id.0)
                    && crate::inspector::socket_val(self, vn.id, &p.name, p.ty_id).is_some();
                if inline {
                    let val = crate::inspector::socket_val(self, vn.id, &p.name, p.ty_id).unwrap();
                    let lp = cam.to_screen(pos2(wr.left() + 8.0, wy), origin);
                    painter.text(
                        lp,
                        Align2::LEFT_CENTER,
                        &p.name,
                        pin_font.clone(),
                        Color32::from_gray(190),
                    );
                    // Place the value field on the LEFT (input) side of the row, right after the
                    // socket name, and cap it before any output label sharing this row: inputs are
                    // edited on the left, outputs read on the right, so the two no longer overlap.
                    // (The old right-anchored field collided with the output's right-aligned label
                    // whenever an unconnected input and an output landed on the same row.)
                    let char_w = 6.0; // ~monospace advance in world units at this font size
                    let name_w = p.name.chars().count() as f32 * char_w;
                    let field_l = wr.left() + 8.0 + name_w + 6.0;
                    let out_here = if hide_outputs {
                        None
                    } else {
                        vn.outputs.get(j)
                    };
                    let field_r = match out_here {
                        Some(o) => {
                            let ow =
                                format!("{}: {}", o.name, o.ty).chars().count() as f32 * char_w;
                            (wr.right() - 10.0 - ow - 6.0).max(field_l + 24.0)
                        }
                        None => wr.right() - 8.0,
                    };
                    let fl = cam.to_screen(pos2(field_l, wy), origin);
                    let fr = cam.to_screen(pos2(field_r, wy), origin);
                    let field = egui::Rect::from_min_max(
                        pos2(fl.x, fl.y - 8.0 * zoom),
                        pos2(fr.x, fl.y + 8.0 * zoom),
                    );
                    let mut edited = val;
                    let changed = zoomed_widget(ui, zoom, |ui| match &mut edited {
                        crate::inspector::SocketVal::F(x) => {
                            ui.put(field, egui::DragValue::new(x).speed(0.05)).changed()
                        }
                        crate::inspector::SocketVal::U(x) => {
                            ui.put(field, egui::DragValue::new(x)).changed()
                        }
                        crate::inspector::SocketVal::I(x) => {
                            ui.put(field, egui::DragValue::new(x)).changed()
                        }
                        crate::inspector::SocketVal::B(x) => {
                            ui.put(field, egui::Checkbox::without_text(x)).changed()
                        }
                    });
                    if changed {
                        inline_edits.push((vn.id, p.name.to_string(), p.ty_id, edited));
                    }
                } else {
                    painter.text(
                        cam.to_screen(pos2(wr.left() + 10.0, wy), origin),
                        Align2::LEFT_CENTER,
                        format!("{}: {}", p.name, p.ty),
                        pin_font.clone(),
                        Color32::from_gray(190),
                    );
                }
            }
            for (j, p) in vn.outputs.iter().enumerate() {
                if collapsed || hide_outputs {
                    break;
                }
                let wy = wr.top() + self.pins_top(vn.id.0) + (j as f32 + 0.5) * PIN_ROW;
                let pin = cam.to_screen(pos2(wr.right(), wy), origin);
                let hl = self.pin_highlight(vn.id, &p.name, false);
                painter.circle_filled(
                    pin,
                    if hl.is_some() { 5.0 } else { 3.5 } * zoom,
                    hl.unwrap_or_else(|| value_color(p.ty_id)),
                );
                painter.text(
                    cam.to_screen(pos2(wr.right() - 10.0, wy), origin),
                    Align2::RIGHT_CENTER,
                    format!("{}: {}", p.name, p.ty),
                    pin_font.clone(),
                    Color32::from_gray(190),
                );
            }

            // Grey virtual socket (Blender's empty trailing socket) — dragging a wire to/from it
            // materialises a new port. Group Input: trailing OUTPUT; Group Output: trailing INPUT.
            if !collapsed && (hide_inputs || hide_outputs) {
                let grey = Color32::from_gray(120);
                if hide_inputs {
                    let wy = wr.top()
                        + self.pins_top(vn.id.0)
                        + (vn.outputs.len() as f32 + 0.5) * PIN_ROW;
                    let pin = cam.to_screen(pos2(wr.right(), wy), origin);
                    let hl = self.pin_highlight(vn.id, VIRTUAL_PORT, false);
                    painter.circle_stroke(pin, 3.5 * zoom, Stroke::new(1.5 * zoom, grey));
                    painter.text(
                        cam.to_screen(pos2(wr.right() - 10.0, wy), origin),
                        Align2::RIGHT_CENTER,
                        "＋",
                        pin_font.clone(),
                        hl.unwrap_or(grey),
                    );
                } else {
                    let wy = wr.top()
                        + self.pins_top(vn.id.0)
                        + (vn.inputs.len() as f32 + 0.5) * PIN_ROW;
                    let pin = cam.to_screen(pos2(wr.left(), wy), origin);
                    let hl = self.pin_highlight(vn.id, VIRTUAL_PORT, true);
                    painter.circle_stroke(pin, 3.5 * zoom, Stroke::new(1.5 * zoom, grey));
                    painter.text(
                        cam.to_screen(pos2(wr.left() + 10.0, wy), origin),
                        Align2::LEFT_CENTER,
                        "＋",
                        pin_font.clone(),
                        hl.unwrap_or(grey),
                    );
                }
            }

            // On-node value fields (Blender edits scalar values right on the node): render each
            // bool/int/float config param below the pins as an editable widget.
            if !collapsed && zoom >= 0.6 {
                let params = self.node_scalar_params(vn.id.0);
                if !params.is_empty() {
                    let n_pins = vn.inputs.len().max(vn.outputs.len());
                    let ptop = wr.top() + self.pins_top(vn.id.0) + n_pins as f32 * PIN_ROW;
                    for (k, (name, kind, cur)) in params.iter().enumerate() {
                        let wy = ptop + (k as f32 + 0.5) * PIN_ROW;
                        let is_enum = matches!(kind, octans_core::ParamKind::Enum { .. });
                        // Enum (operation) dropdowns fill the whole row like Blender's Math node
                        // header — no left label. Scalars keep a left name + a right-aligned box.
                        let field = if is_enum {
                            egui::Rect::from_min_max(
                                cam.to_screen(pos2(wr.left() + 8.0, wy - 8.0), origin),
                                cam.to_screen(pos2(wr.right() - 8.0, wy + 8.0), origin),
                            )
                        } else {
                            painter.text(
                                cam.to_screen(pos2(wr.left() + 8.0, wy), origin),
                                Align2::LEFT_CENTER,
                                name,
                                pin_font.clone(),
                                Color32::from_gray(190),
                            );
                            let w = 62.0 * zoom;
                            egui::Rect::from_min_size(
                                cam.to_screen(pos2(wr.right() - 8.0, wy), origin)
                                    - egui::vec2(w, 8.0 * zoom),
                                egui::vec2(w, 16.0 * zoom),
                            )
                        };
                        zoomed_widget(ui, zoom, |ui| match kind {
                            octans_core::ParamKind::Bool => {
                                let mut b = cur.as_bool().unwrap_or(false);
                                if ui
                                    .put(field, egui::Checkbox::without_text(&mut b))
                                    .changed()
                                {
                                    param_edits.push((vn.id.0, name.clone(), serde_json::json!(b)));
                                }
                            }
                            octans_core::ParamKind::Int { min, max } => {
                                let mut v = cur.as_i64().unwrap_or(0);
                                let mut dv = egui::DragValue::new(&mut v);
                                if let (Some(lo), Some(hi)) = (min, max) {
                                    dv = dv.range(*lo as i64..=*hi as i64);
                                }
                                if ui.put(field, dv).changed() {
                                    param_edits.push((vn.id.0, name.clone(), serde_json::json!(v)));
                                }
                            }
                            octans_core::ParamKind::Float { min, max } => {
                                let mut v = cur.as_f64().unwrap_or(0.0);
                                let mut dv = egui::DragValue::new(&mut v).speed(0.05);
                                if let (Some(lo), Some(hi)) = (min, max) {
                                    dv = dv.range(*lo..=*hi);
                                }
                                if ui.put(field, dv).changed() {
                                    param_edits.push((vn.id.0, name.clone(), serde_json::json!(v)));
                                }
                            }
                            octans_core::ParamKind::Enum { options } => {
                                let curs = cur.as_str().unwrap_or("").to_string();
                                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(field), |ui| {
                                    if let Some(picked) = crate::params::enum_dropdown(
                                        ui,
                                        ("on-node-op", vn.id.0, name.as_str()),
                                        &curs,
                                        options,
                                        field.width(),
                                    ) {
                                        param_edits.push((
                                            vn.id.0,
                                            name.clone(),
                                            serde_json::json!(picked),
                                        ));
                                    }
                                });
                            }
                            _ => {}
                        });
                    }
                }
            }

            // Inline output preview (P): a thumbnail/value swatch of the node's first output.
            if self.previewed.contains(&vn.id.0) && !collapsed {
                if let Some(p) = vn.outputs.first() {
                    let key = (vn.id.0, self.view.nodes[vn.id.0].outputs[0].name.clone());
                    let strip = egui::Rect::from_min_max(
                        cam.to_screen(pos2(wr.left() + 4.0, wr.bottom() - 74.0), origin),
                        cam.to_screen(pos2(wr.right() - 4.0, wr.bottom() - 4.0), origin),
                    );
                    painter.rect_filled(strip, CornerRadius::same(3), Color32::from_gray(18));
                    let (text, col) = match self.values.get(&(vn.id.0, p.name.as_str())) {
                        Some(v) => {
                            if let Some(img) = v.downcast_ref::<octans_nodes::Image>() {
                                (format!("🖼 {}×{}", img.w, img.h), Color32::from_gray(210))
                            } else if let Some(c) = crate::inspector::scalar_components(v) {
                                (
                                    crate::inspector::fmt_components_pub(&c),
                                    Color32::from_gray(225),
                                )
                            } else {
                                ("(no preview)".to_string(), Color32::from_gray(130))
                            }
                        }
                        None => ("— not produced".to_string(), Color32::from_gray(130)),
                    };
                    painter.text(
                        strip.center(),
                        Align2::CENTER_CENTER,
                        text,
                        FontId::monospace((12.0 * zoom).max(8.0)),
                        col,
                    );
                    let _ = key;
                }
            }

            if overlay {
                let last = self
                    .engine
                    .as_ref()
                    .map(|e| e.profile().node(vn.id).last.as_secs_f64())
                    .unwrap_or(0.0);
                let frac = (last / max_last) as f32;
                painter.text(
                    cam.to_screen(pos2(wr.left() + 6.0, wr.bottom() - 14.0), origin),
                    Align2::LEFT_TOP,
                    format!("{:.0} µs", last * 1e6),
                    pin_font.clone(),
                    Color32::from_rgb(
                        (120.0 + 135.0 * frac) as u8,
                        (120.0 * (1.0 - frac)) as u8,
                        90,
                    ),
                );
            }

            // Hover for details; click to select (opens the inspector); drag to reposition.
            // (`resp` was registered above, before the pins/fields, so they win their own areas.)
            // Composite nodes are boxes you can OPEN: ⛶ button / double-click → fullscreen tabs.
            if self.composite_branches.contains_key(&vn.id.0) {
                if resp.double_clicked() {
                    expand = Some(vn.id.0);
                }
                let btn = egui::Rect::from_center_size(
                    cam.to_screen(pos2(wr.right() - 9.0, wr.top() + 9.0), origin),
                    egui::Vec2::splat(14.0 * zoom.max(0.7)),
                );
                painter.text(
                    btn.center(),
                    Align2::CENTER_CENTER,
                    "↳",
                    FontId::proportional((13.0 * zoom).max(9.0)),
                    Color32::from_gray(210),
                );
                let bresp = ui.interact(
                    btn,
                    egui::Id::new(("expand", vn.id.0)),
                    egui::Sense::click(),
                );
                if bresp.clicked() {
                    expand = Some(vn.id.0);
                }
                bresp.on_hover_text("enter this group/loop to edit its body (Tab)");
                // ▾/▸ collapse toggle: a container ↔ a plain node.
                let is_collapsed = self.collapsed.contains(&vn.id.0);
                let cbtn = egui::Rect::from_center_size(
                    cam.to_screen(pos2(wr.right() - 26.0, wr.top() + 9.0), origin),
                    egui::Vec2::splat(14.0 * zoom.max(0.7)),
                );
                painter.text(
                    cbtn.center(),
                    Align2::CENTER_CENTER,
                    if is_collapsed { "▸" } else { "▾" },
                    FontId::proportional((11.0 * zoom).max(8.0)),
                    Color32::from_gray(200),
                );
                let cresp = ui.interact(
                    cbtn,
                    egui::Id::new(("collapse", vn.id.0)),
                    egui::Sense::click(),
                );
                if cresp.clicked() {
                    collapse_click = Some(vn.id.0);
                }
                cresp.on_hover_text(if is_collapsed {
                    "expand into a container"
                } else {
                    "collapse to a plain node"
                });
            }
            // Double-clicking a plain node (composites open on double-click, handled above) starts
            // an inline rename, matching Blender's F2/double-click-to-rename.
            if !self.composite_branches.contains_key(&vn.id.0) && resp.double_clicked() {
                dbl_rename = Some(vn.id.0);
            }
            // Node drag is a PRIMARY-button gesture (a right/middle drag over a node is a knife or
            // lazy-connect, not a move).
            if resp.drag_started_by(egui::PointerButton::Primary) {
                drag_started = Some(vn.id);
            }
            if resp.dragged_by(egui::PointerButton::Primary) {
                drag = Some((vn.id, resp.drag_delta()));
            }
            if resp.drag_stopped_by(egui::PointerButton::Primary) {
                drag_stopped = Some(vn.id);
            }
            if resp.clicked() {
                clicked = Some(vn.id);
                // A click landing on a branch tab switches branches; one on a body node inside a
                // container selects that inner node. Both are hit-tested here (rather than via
                // their own interacts) so the container keeps ONE interact and stays draggable
                // from anywhere in its box — its box interact otherwise sits on top of them.
                if let Some(p) = resp.interact_pointer_pos() {
                    if let Some((cid, ti, _)) = tab_hits
                        .iter()
                        .find(|(cid, _, tr)| *cid == vn.id.0 && tr.contains(p))
                    {
                        tab_click = Some((*cid, *ti));
                    } else if let Some((cid, tab, i, ..)) =
                        body_hits.iter().find(|(_, _, _, br, ..)| br.contains(p))
                    {
                        body_click = Some((*cid, *tab, *i));
                    }
                }
            }
            if resp.hovered() {
                let last = &self.last_tick;
                resp.on_hover_ui(|ui| {
                    ui.strong(format!("{} #{}", vn.label, vn.id.0));
                    match last {
                        Some(t) if t.faulted.contains(&vn.id) => {
                            ui.colored_label(Color32::from_rgb(240, 90, 90), "FAULTED");
                            if let Some(f) = t.fault_msgs.iter().find(|f| f.node == vn.id) {
                                ui.label(&f.message);
                            }
                        }
                        Some(t) if t.skipped.contains(&vn.id) => {
                            ui.colored_label(
                                Color32::from_rgb(200, 200, 120),
                                "skipped — a required input was absent this tick",
                            );
                        }
                        Some(_) => {
                            ui.colored_label(Color32::from_rgb(140, 200, 140), "ok");
                        }
                        None => {
                            ui.weak("not run yet");
                        }
                    }
                    if !vn.inputs.is_empty() {
                        ui.separator();
                        ui.weak("inputs");
                        for p in &vn.inputs {
                            let opt = if p.optional { "  (optional)" } else { "" };
                            ui.monospace(format!("  {}: {}{}", p.name, p.ty, opt));
                        }
                    }
                    if !vn.outputs.is_empty() {
                        ui.weak("outputs");
                        for p in &vn.outputs {
                            ui.monospace(format!("  {}: {}", p.name, p.ty));
                        }
                    }
                });
            }
        }

        // A double-click on a plain node armed a rename; open it (unless one's already open).
        if let Some(id) = dbl_rename {
            if self.rename_active.is_none() {
                let cur = self.node_labels.get(&id).cloned().unwrap_or_default();
                self.rename_active = Some((id, cur));
            }
        }
        // Inline rename box (F2 / double-click): a TextEdit floating over the node's header.
        // Enter or a click elsewhere commits; Esc cancels. An empty name clears the custom label.
        if let Some(hdr) = rename_header {
            if let Some((id, mut draft)) = self.rename_active.take() {
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                // A rename is a transient text entry, so keep it READABLE at any zoom: floor its
                // scale (so the font doesn't shrink into an unusable sliver at low zoom) and give
                // the box a matching minimum size (the raw header rect can be a few px tall when
                // zoomed far out). At normal/high zoom it tracks the node like the value fields.
                let rzoom = zoom.max(0.8);
                let rhdr = egui::Rect::from_min_size(
                    hdr.min,
                    egui::vec2(hdr.width().max(90.0 * rzoom), TITLE_H * rzoom),
                );
                let field = zoomed_widget(ui, rzoom, |ui| {
                    ui.put(
                        rhdr,
                        egui::TextEdit::singleline(&mut draft)
                            .font(egui::TextStyle::Monospace)
                            .hint_text("name"),
                    )
                });
                field.request_focus();
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if esc {
                    // cancel — discard the draft, keep the old label
                } else if enter || field.lost_focus() {
                    if draft.trim().is_empty() {
                        self.node_labels.remove(&id);
                    } else {
                        self.node_labels.insert(id, draft);
                    }
                } else {
                    self.rename_active = Some((id, draft));
                }
            }
        }

        // Apply inline socket edits (live tweak; coalesces per node+port like the panel editor).
        for (node, port, ty_id, val) in inline_edits {
            let Some(v) = crate::inspector::socket_value(ty_id, val) else {
                continue;
            };
            let before = self.socket_json(node, &port);
            let _ = self.graph.set_input_default(node, &port, v);
            let after = self.socket_json(node, &port);
            use crate::history::EditAction;
            match self.undo_stack.last_mut() {
                Some(EditAction::SocketEdit {
                    node: n,
                    port: pr,
                    after: a,
                    ..
                }) if *n == node.0 && *pr == port => {
                    *a = after;
                    self.redo_stack.clear();
                }
                _ => self.push_edit(EditAction::SocketEdit {
                    node: node.0,
                    port: port.clone(),
                    before,
                    after,
                }),
            }
            if self.compile_error.is_some() {
                self.recompile();
            }
        }

        // Apply on-node value-field edits (config params like threshold), one undoable ParamEdit.
        for (id, field, value) in param_edits {
            self.set_param_field(id, &field, value);
        }

        // Body-node hover tooltips only (Sense::hover, so the press is NOT captured — the parent
        // container keeps its drag). The click that selects an inner node is hit-tested against
        // these rects in the parent's click handler above.
        for (cid, _tab, i, br, label, branch) in &body_hits {
            let bresp = ui.interact(
                *br,
                egui::Id::new(("body-node-hover", cid, i)),
                egui::Sense::hover(),
            );
            if bresp.hovered() {
                bresp.on_hover_text(format!("{label} — click to edit (template `{branch}`)"));
            }
        }

        if let Some(id) = expand {
            // Enter (Tab into) the composite — recurse the whole editing view into its body.
            self.enter_request = Some(id);
        }
        // Container interactions: branch-tab switch and collapse both change the box size.
        if let Some((id, i)) = tab_click {
            self.branch_tab_of.insert(id, i);
            self.body_sel = None;
            self.body_param_edit = None;
            self.relayout();
        }
        if let Some(id) = collapse_click {
            if !self.collapsed.remove(&id) {
                self.collapsed.insert(id);
            }
            self.relayout();
        }

        // Apply selection after the loop. Shift-click toggles membership in the multi-selection
        // (for capture-as-template); a plain click single-selects (inspector) and resets the set.
        if let Some(id) = clicked.filter(|_| !grabbing) {
            // Skip container selection when the click actually landed on an inner body node or a
            // branch tab (handled separately) — otherwise select/toggle as usual.
            if body_click.is_none() && tab_click.is_none() {
                self.iface_selected = false;
                self.body_sel = None;
                self.body_param_edit = None;
                let (mshift, mctrl) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
                if mctrl && mshift {
                    // Node Wrangler "Link to Viewer" (Ctrl+Shift+Click): one-click preview of any
                    // node's output. Octans has no separate Viewer node, so pin the inline output
                    // preview and open the inspector on it (repeat to unpin). The preview reserves
                    // a strip, so relayout to grow the box.
                    if !self.previewed.remove(&id.0) {
                        self.previewed.insert(id.0);
                    }
                    self.selected = Some(id);
                    self.sel_set.clear();
                    self.sel_set.insert(id.0);
                    self.show_right_panel = true;
                    self.relayout();
                } else if mshift {
                    if !self.sel_set.remove(&id.0) {
                        self.sel_set.insert(id.0);
                    }
                } else {
                    self.sel_set.clear();
                    self.selected = if self.selected == Some(id) {
                        None
                    } else {
                        self.sel_set.insert(id.0);
                        Some(id)
                    };
                }
            }
        }
        // A click on a node INSIDE a container selects it for template editing.
        if let Some((cid, tab, idx)) = body_click {
            self.iface_selected = false;
            self.body_sel = Some((cid, tab, idx));
            self.body_param_edit = None;
            self.selected = Some(NodeId(cid));
            self.sel_set.clear();
            self.sel_set.insert(cid);
        }
        // Apply a node drag: move it in world space and remember the manual position. The whole
        // drag is recorded as ONE undoable MoveNode (captured at start, pushed at stop).
        if let Some(id) = drag_started.filter(|_| drag_free) {
            // The move group: the whole multi-selection if the grabbed node is in it, else just
            // the grabbed node.
            let members: Vec<usize> = if self.sel_set.contains(&id.0) && self.sel_set.len() > 1 {
                self.sel_set.iter().copied().collect()
            } else {
                vec![id.0]
            };
            let before = members
                .iter()
                .map(|&m| (m, self.manual_pos.get(&m).map(|p| (p.x, p.y))))
                .collect();
            self.drag_start = Some((id.0, before));
        }
        if let Some((_, d)) = drag.filter(|_| drag_free) {
            let snap = ui.input(|i| i.modifiers.command); // Ctrl-drag snaps to grid (Blender)
            if let Some((_, members)) = self.drag_start.clone() {
                for (m, _) in members {
                    if let Some(r) = self.layout.rects.get(m) {
                        let size = r.size();
                        let mut pos = r.min + d / zoom;
                        if snap {
                            pos = Self::snap_pos(pos);
                        }
                        self.manual_pos.insert(m, pos);
                        self.layout.rects[m] = egui::Rect::from_min_size(pos, size);
                    }
                }
            }
        }
        if let Some(id) = drag_stopped.filter(|_| drag_free) {
            if let Some((sid, before)) = self.drag_start.take() {
                if sid == id.0 {
                    // A lone node dropped ONTO a container absorbs into its body (Blender: drag a
                    // node into a zone). Multi-drags never absorb — they just move.
                    let center = self.layout.rects[id.0].center();
                    let solo = before.len() == 1;
                    let target = if solo {
                        self.containers
                            .keys()
                            .copied()
                            .filter(|&c| c != id.0)
                            .find(|&c| self.layout.rects.get(c).is_some_and(|r| r.contains(center)))
                    } else {
                        None
                    };
                    if let Some(c) = target {
                        if self.absorb_into_container(c, id.0) {
                            // absorb records its own compound edit + rebuilds
                        } else {
                            let after = self.layout.rects[id.0].min;
                            self.push_edit(crate::history::EditAction::MoveNode {
                                id: id.0,
                                before: before[0].1,
                                after: (after.x, after.y),
                            });
                        }
                    } else if solo
                        && self.try_splice_on_edge(id, center, origin, cam, &out_pin, &in_pin)
                    {
                        // Node dropped on a wire → spliced inline (records its own edit).
                    } else {
                        // Record each moved node's displacement as ONE compound undo step.
                        let moves: Vec<crate::history::EditAction> = before
                            .iter()
                            .filter_map(|&(m, b)| {
                                let after = self.layout.rects.get(m)?.min;
                                (b != Some((after.x, after.y))).then_some(
                                    crate::history::EditAction::MoveNode {
                                        id: m,
                                        before: b,
                                        after: (after.x, after.y),
                                    },
                                )
                            })
                            .collect();
                        match moves.len() {
                            0 => {}
                            1 => self.push_edit(moves.into_iter().next().unwrap()),
                            _ => self.push_edit(crate::history::EditAction::Compound(moves)),
                        }
                    }
                }
            }
        }

        // Group-frame dragging: grab a frame's header strip to move the WHOLE zone (all its
        // members) at once, recorded as one undo step. The header sits above the members, so it
        // never competes with dragging an individual node.
        for (name, hdr, members) in &frame_headers {
            let fresp = ui.interact(
                *hdr,
                egui::Id::new(("frame", name)),
                egui::Sense::click_and_drag(),
            );
            if fresp.drag_started() {
                let before = members
                    .iter()
                    .map(|&m| (m, self.manual_pos.get(&m).map(|p| (p.x, p.y))))
                    .collect();
                self.frame_drag = Some((name.clone(), before));
            }
            if fresp.dragged() {
                let d = fresp.drag_delta() / zoom;
                for &m in members {
                    if let Some(r) = self.layout.rects.get(m) {
                        let pos = r.min + d;
                        let size = r.size();
                        self.manual_pos.insert(m, pos);
                        self.layout.rects[m] = egui::Rect::from_min_size(pos, size);
                    }
                }
            }
            if fresp.drag_stopped() {
                if let Some((_, before)) = self.frame_drag.take() {
                    let moves: Vec<crate::history::EditAction> = before
                        .iter()
                        .filter_map(|&(m, b)| {
                            let after = self.layout.rects.get(m)?.min;
                            (b != Some((after.x, after.y))).then_some(
                                crate::history::EditAction::MoveNode {
                                    id: m,
                                    before: b,
                                    after: (after.x, after.y),
                                },
                            )
                        })
                        .collect();
                    match moves.len() {
                        0 => {}
                        1 => self.push_edit(moves.into_iter().next().unwrap()),
                        _ => self.push_edit(crate::history::EditAction::Compound(moves)),
                    }
                }
            }
            fresp.on_hover_text("drag to move this whole group");
        }

        // --- wiring: drag an output pin onto an input pin to connect; right-click an input to
        // disconnect. Pin interactions are allocated last, so they win the pointer over nodes. ---
        let pin_r = 6.0 * zoom.max(0.6);
        let mut rubber: Option<(Pos2, Pos2)> = None;
        let mut connect: Option<(NodeId, String, NodeId, String)> = None;
        let mut disconnect: Option<(NodeId, String)> = None;

        let reach = 16.0 * zoom.max(0.6);
        // A wire drag released in empty space: (screen pos, world pos, source).
        let mut open_search: Option<(Pos2, Pos2, crate::PendingWire)> = None;
        for ((nid, port), &p) in &out_pin {
            let rect = egui::Rect::from_center_size(p, egui::Vec2::splat(2.0 * pin_r));
            let resp = ui.interact(
                rect,
                egui::Id::new(("outpin", nid, port)),
                egui::Sense::drag(),
            );
            if resp.drag_started() {
                // Highlight compatible INPUT sockets while dragging from this output.
                self.drag_src = Some((NodeId(*nid), port.clone(), true));
            }
            if resp.dragged() {
                if let Some(cur) = resp.interact_pointer_pos() {
                    rubber = Some((p, cur));
                }
            }
            if resp.drag_stopped() {
                self.drag_src = None;
                if let Some(cur) = resp.interact_pointer_pos() {
                    // nearest input pin within reach
                    let mut best: Option<(usize, String, f32)> = None;
                    for ((tn, tp), &q) in &in_pin {
                        let d = q.distance(cur);
                        if d < reach && best.as_ref().is_none_or(|(_, _, bd)| d < *bd) {
                            best = Some((*tn, tp.clone(), d));
                        }
                    }
                    if let Some((tn, tp, _)) = best {
                        connect = Some((NodeId(*nid), port.clone(), NodeId(tn), tp));
                    } else if let Some(ty) = self.port_type(NodeId(*nid), port, false) {
                        // Empty space → link-drag-search: open the add menu, auto-wire on pick.
                        let world = ((cur - origin - cam.pan) / cam.zoom).to_pos2();
                        open_search = Some((
                            cur,
                            world,
                            crate::PendingWire::FromOutput(NodeId(*nid), port.clone(), ty),
                        ));
                    }
                }
            }
        }
        for ((nid, port), &p) in &in_pin {
            let rect = egui::Rect::from_center_size(p, egui::Vec2::splat(2.0 * pin_r));
            let resp = ui.interact(
                rect,
                egui::Id::new(("inpin", nid, port)),
                egui::Sense::click_and_drag(),
            );
            // Blender: dragging a CONNECTED input grabs its link and moves it (the edge is removed
            // now, re-made on drop); an EMPTY input pulls a fresh noodle toward a source.
            if resp.drag_started() {
                let src = self
                    .graph
                    .edges()
                    .find(|e| e.to.0 == *nid && e.to_port == port)
                    .map(|e| (e.from, e.from_port.to_string()));
                if let Some((s, sp)) = src {
                    self.disconnect_edit(NodeId(*nid), port);
                    // Moving a grabbed link: its free end seeks an INPUT, so highlight compatible
                    // inputs against the link's (output) source.
                    self.drag_src = Some((s, sp.clone(), true));
                    self.wire_grab = Some((s, sp));
                } else {
                    // Empty input drag: seeking a SOURCE output, so highlight compatible outputs.
                    self.drag_src = Some((NodeId(*nid), port.clone(), false));
                }
            }
            if resp.dragged() {
                if let Some(cur) = resp.interact_pointer_pos() {
                    // grabbed link → rubber from its source; empty input → from this pin
                    let from = self
                        .wire_grab
                        .as_ref()
                        .and_then(|(s, sp)| out_pin.get(&(s.0, sp.clone())).copied())
                        .unwrap_or(p);
                    rubber = Some((from, cur));
                }
            }
            if resp.drag_stopped() {
                self.drag_src = None;
                if let Some(cur) = resp.interact_pointer_pos() {
                    // nearest INPUT pin within reach (where the link lands)
                    let mut best_in: Option<(usize, String, f32)> = None;
                    for ((tn, tp), &q) in &in_pin {
                        let d = q.distance(cur);
                        if d < reach && best_in.as_ref().is_none_or(|(_, _, bd)| d < *bd) {
                            best_in = Some((*tn, tp.clone(), d));
                        }
                    }
                    match self.wire_grab.take() {
                        // Moving a grabbed link: drop on an input → reconnect there; drop in empty
                        // space → leave it disconnected (deleted). Its source is the old feeder.
                        Some((s, sp)) => {
                            if let Some((tn, tp, _)) = best_in {
                                connect = Some((s, sp, NodeId(tn), tp));
                            }
                        }
                        // Empty input drag → find a SOURCE output (or open the search).
                        None => {
                            let mut best_out: Option<(usize, String, f32)> = None;
                            for ((fna, fpa), &q) in &out_pin {
                                let d = q.distance(cur);
                                if d < reach && best_out.as_ref().is_none_or(|(_, _, bd)| d < *bd) {
                                    best_out = Some((*fna, fpa.clone(), d));
                                }
                            }
                            if let Some((fna, fpa, _)) = best_out {
                                connect = Some((NodeId(fna), fpa, NodeId(*nid), port.clone()));
                            } else if let Some(ty) = self.port_type(NodeId(*nid), port, true) {
                                let world = ((cur - origin - cam.pan) / cam.zoom).to_pos2();
                                open_search = Some((
                                    cur,
                                    world,
                                    crate::PendingWire::ToInput(NodeId(*nid), port.clone(), ty),
                                ));
                            }
                        }
                    }
                }
            }
            if resp.secondary_clicked() {
                disconnect = Some((NodeId(*nid), port.clone()));
            }
            if resp.hovered() {
                resp.on_hover_text(
                    "drag: empty pulls a wire, linked moves the link · right-click disconnects",
                );
            }
        }
        if let Some((screen, world, pending)) = open_search {
            self.add_menu_at = Some((screen, world));
            self.add_menu_filter.clear();
            self.pending_wire = Some(pending);
        }

        if let Some((a, b)) = rubber {
            let dx = ((b.x - a.x).abs() * 0.5).max(30.0 * zoom);
            painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                [a, pos2(a.x + dx, a.y), pos2(b.x - dx, b.y), b],
                false,
                Color32::TRANSPARENT,
                Stroke::new(2.0, Color32::from_rgb(232, 194, 64)),
            ));
        }
        if let Some((fnode, fport, tnode, tport)) = connect {
            if fport == VIRTUAL_PORT || tport == VIRTUAL_PORT {
                self.connect_via_virtual(fnode, &fport, tnode, &tport);
            } else {
                self.try_connect(fnode, &fport, tnode, &tport);
            }
        }
        if let Some((tnode, tport)) = disconnect {
            self.disconnect_edit(tnode, &tport);
        }

        // Lazy-connect (Alt+RMB): draw a guide from the source node to the cursor while dragging;
        // on release, wire the source to whatever node is under the cursor.
        if let Some(src) = self.lazy_connect {
            if let Some(sr) = self.layout.rects.get(src) {
                let from = cam.to_screen_rect(*sr, origin).center();
                if let Some(cur) = resp
                    .hover_pos()
                    .or_else(|| ui.input(|i| i.pointer.hover_pos()))
                {
                    painter.line_segment(
                        [from, cur],
                        Stroke::new(2.0, Color32::from_rgb(120, 210, 240)),
                    );
                }
            }
            if resolve_lazy {
                let target = cursor_world.and_then(|w| self.node_at_world(w));
                self.lazy_connect = None;
                if let Some(tgt) = target {
                    self.lazy_connect_nodes(src, tgt);
                }
            }
        }

        // Knife stroke: draw it as a bright dashed slash (discoverable), and on release sever every
        // wire whose DRAWN bezier it crosses (sampled — not the straight chord, so bowed wires cut
        // where they visually cross).
        if self.cut_stroke.len() >= 2 {
            painter.add(egui::Shape::line(
                self.cut_stroke.clone(),
                Stroke::new(2.5, Color32::from_rgb(240, 80, 80)),
            ));
        }
        if resolve_cut {
            let stroke = std::mem::take(&mut self.cut_stroke);
            self.knife_arm = false;
            let mut cuts: Vec<(NodeId, String)> = Vec::new();
            for e in &self.view.edges {
                let (Some(&a), Some(&b)) = (
                    out_pin.get(&(e.from.0, e.from_port.clone())),
                    in_pin.get(&(e.to.0, e.to_port.clone())),
                ) else {
                    continue;
                };
                if stroke_crosses_edge(&stroke, a, b, zoom) {
                    cuts.push((e.to, e.to_port.clone()));
                }
            }
            cuts.sort_by(|a, b| (a.0 .0, &a.1).cmp(&(b.0 .0, &b.1)));
            cuts.dedup();
            for (to, tp) in cuts {
                self.disconnect_edit(to, &tp);
            }
        }

        // A zone's interface is now real Group Input / Group Output nodes in the body graph
        // (drawn + wired like any node), so there's no separate interface overlay to draw.

        // Box-select rectangle on top of everything.
        if let Some(rect) = box_rect {
            painter.rect_filled(
                rect,
                CornerRadius::same(2),
                Color32::from_rgba_unmultiplied(120, 170, 240, 30),
            );
            painter.rect_stroke(
                rect,
                CornerRadius::same(2),
                Stroke::new(1.0, Color32::from_rgb(120, 170, 240)),
                StrokeKind::Inside,
            );
        }

        // Minimap overlay (bottom-right): a scaled overview + the viewport rect; click to recenter.
        self.minimap(ui, &painter, resp.rect, origin);
    }

    /// Draw a small overview of the whole graph in the canvas's bottom-right corner. Clicking (or
    /// dragging) inside recenters the camera on that world point.
    fn minimap(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        area: egui::Rect,
        origin: Pos2,
    ) {
        // graph bounds in world space
        let mut bounds: Option<egui::Rect> = None;
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let r = self.layout.rects[vn.id.0];
            bounds = Some(bounds.map_or(r, |b| b.union(r)));
        }
        let Some(b) = bounds else { return };
        let b = b.expand(40.0);
        let size = egui::vec2(190.0, 130.0);
        let map_rect =
            egui::Rect::from_min_size(area.right_bottom() - size - egui::vec2(10.0, 10.0), size);
        // fit world bounds into the map
        let s =
            (map_rect.width() / b.width().max(1.0)).min(map_rect.height() / b.height().max(1.0));
        let to_map = |w: Pos2| map_rect.min + ((w - b.min) * s) + egui::vec2(4.0, 4.0);

        painter.rect_filled(
            map_rect,
            CornerRadius::same(4),
            Color32::from_rgba_unmultiplied(16, 18, 22, 220),
        );
        painter.rect_stroke(
            map_rect,
            CornerRadius::same(4),
            Stroke::new(1.0, Color32::from_gray(70)),
            StrokeKind::Inside,
        );
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let r = self.layout.rects[vn.id.0];
            let mr = egui::Rect::from_min_max(to_map(r.min), to_map(r.max));
            let cat = vn.label.split('.').nth(1).unwrap_or("misc");
            painter.rect_filled(mr, CornerRadius::same(1), category_color(cat));
        }
        // current viewport as a rectangle in world space → map
        let vw_min = ((area.min - origin - self.camera.pan) / self.camera.zoom).to_pos2();
        let vw_max = ((area.max - origin - self.camera.pan) / self.camera.zoom).to_pos2();
        let vp = egui::Rect::from_min_max(to_map(vw_min), to_map(vw_max)).intersect(map_rect);
        painter.rect_stroke(
            vp,
            CornerRadius::same(2),
            Stroke::new(1.0, crate::theme::ACCENT),
            StrokeKind::Inside,
        );
        // click/drag → recenter
        let resp = ui.interact(
            map_rect,
            egui::Id::new("minimap"),
            egui::Sense::click_and_drag(),
        );
        if let Some(p) = resp.interact_pointer_pos() {
            if resp.clicked() || resp.dragged() {
                // map point → world
                let world = b.min + (p - map_rect.min - egui::vec2(4.0, 4.0)) / s;
                // center the viewport on `world`
                let center_screen = area.center();
                self.camera.pan = (center_screen - origin) - world.to_vec2() * self.camera.zoom;
            }
        }
    }
}

impl OctansApp {
    /// If node `id` (dropped at screen `center`) sits on a wire, splice it inline: the wire
    /// `from→to` becomes `from→id` and `id→to`, using the node's first type-compatible ports.
    /// Records one Compound. Returns whether it spliced.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_splice_on_edge(
        &mut self,
        id: NodeId,
        center: Pos2,
        origin: Pos2,
        cam: crate::Camera,
        out_pin: &HashMap<(usize, String), Pos2>,
        in_pin: &HashMap<(usize, String), Pos2>,
    ) -> bool {
        let cs = cam.to_screen(center, origin);
        // Find the nearest edge whose pin-to-pin segment passes near the node center, excluding
        // edges already touching the node.
        let mut best: Option<(f32, usize, String, usize, String)> = None;
        for e in &self.view.edges {
            if e.from == id || e.to == id {
                continue;
            }
            let (Some(&a), Some(&b)) = (
                out_pin.get(&(e.from.0, e.from_port.clone())),
                in_pin.get(&(e.to.0, e.to_port.clone())),
            ) else {
                continue;
            };
            let d = point_seg_dist(cs, a, b);
            if d < 26.0 && best.as_ref().is_none_or(|(bd, ..)| d < *bd) {
                best = Some((d, e.from.0, e.from_port.clone(), e.to.0, e.to_port.clone()));
            }
        }
        let Some((_, f, fp, t, tp)) = best else {
            return false;
        };
        self.splice_node_into_edge(id, NodeId(f), &fp, NodeId(t), &tp)
    }

    /// The wire nearest a screen point, if within a small pixel threshold — hit-tests against the
    /// drawn cubic bezier (not the straight chord), so a right-click lands on the curve you see.
    pub(crate) fn wire_at(
        &self,
        p: Pos2,
        out_pin: &HashMap<(usize, String), Pos2>,
        in_pin: &HashMap<(usize, String), Pos2>,
        zoom: f32,
    ) -> Option<(usize, String, usize, String)> {
        let mut best: Option<(f32, usize, String, usize, String)> = None;
        for e in &self.view.edges {
            let (Some(&a), Some(&b)) = (
                out_pin.get(&(e.from.0, e.from_port.clone())),
                in_pin.get(&(e.to.0, e.to_port.clone())),
            ) else {
                continue;
            };
            let pts = sample_cubic(edge_control_points(a, b, zoom), 24);
            let d = pts
                .windows(2)
                .map(|w| point_seg_dist(p, w[0], w[1]))
                .fold(f32::INFINITY, f32::min);
            if d < 8.0 * zoom.max(0.6) && best.as_ref().is_none_or(|(bd, ..)| d < *bd) {
                best = Some((d, e.from.0, e.from_port.clone(), e.to.0, e.to_port.clone()));
            }
        }
        best.map(|(_, f, fp, t, tp)| (f, fp, t, tp))
    }

    /// Insert a reroute node on an existing wire (Blender's right-click-link ▸ Insert Reroute):
    /// add the node at `world`, splice it in, all as ONE undo step.
    pub(crate) fn insert_reroute_on_edge(
        &mut self,
        from: NodeId,
        fp: &str,
        to: NodeId,
        tp: &str,
        world: Pos2,
    ) {
        let cfg = self
            .port_type(from, fp, false)
            .map(|t| serde_json::json!({ "elem": t.id }))
            .unwrap_or_else(|| serde_json::json!({}));
        self.batched(|app| {
            if let Some(id) = app.add_node_with_config("octans.core.reroute", cfg) {
                app.manual_pos.insert(id.0, world);
                app.splice_node_into_edge(id, from, fp, to, tp);
            }
        });
        self.rebuild_after_edit();
    }

    /// Graph surgery for splice: replace the wire `from→to` with `from→id` and `id→to`, using
    /// `id`'s first type-compatible ports. Records one Compound. Testable without the canvas.
    pub(crate) fn splice_node_into_edge(
        &mut self,
        id: NodeId,
        fromn: NodeId,
        fp: &str,
        ton: NodeId,
        tp: &str,
    ) -> bool {
        if id == fromn || id == ton {
            return false;
        }
        // A reroute adapts to the wire it's dropped on (the palette reroute is hardcoded f64, so
        // otherwise it could only splice f64 wires). Rebuild it with the wire's element type.
        if self.graph.node(id).map(|n| n.node_type()) == Some("octans.core.reroute") {
            if let Some(ty) = self
                .graph
                .node(fromn)
                .and_then(|n| n.outputs().into_iter().find(|p| p.name == fp).map(|p| p.ty))
            {
                if let Some(nn) = self
                    .node_registry
                    .build("octans.core.reroute", &serde_json::json!({ "elem": ty.id }))
                {
                    self.graph.replace_node(id, nn);
                }
            }
        }
        let in_port = self.graph.node(id).and_then(|n| {
            n.inputs()
                .into_iter()
                .find(|p| self.graph.can_connect(fromn, fp, id, p.name).is_ok())
                .map(|p| p.name.to_string())
        });
        let out_port = self.graph.node(id).and_then(|n| {
            n.outputs()
                .into_iter()
                .find(|p| self.graph.can_connect(id, p.name, ton, tp).is_ok())
                .map(|p| p.name.to_string())
        });
        let (Some(ip), Some(op)) = (in_port, out_port) else {
            return false;
        };
        use crate::history::EditAction;
        let mut actions = Vec::new();
        self.graph.remove_edge(fromn, fp, ton, tp);
        // The chosen input `ip` may already be fed; capture + drop those feeders so undo restores
        // them (connect appends, so without this a pre-existing edge into `ip` is lost on undo).
        let replaced_ip: Vec<(usize, String)> = self
            .graph
            .edges()
            .filter(|e| e.to == id && e.to_port == ip)
            .map(|e| (e.from.0, e.from_port.to_string()))
            .collect();
        self.graph.disconnect_input(id, &ip);
        if self.graph.connect(fromn, fp, id, &ip).is_ok() {
            actions.push(EditAction::Connect {
                from: fromn.0,
                from_port: fp.to_string(),
                to: id.0,
                to_port: ip.clone(),
                replaced: replaced_ip,
            });
        }
        if self.graph.connect(id, &op, ton, tp).is_ok() {
            actions.push(EditAction::Connect {
                from: id.0,
                from_port: op.clone(),
                to: ton.0,
                to_port: tp.to_string(),
                replaced: vec![(fromn.0, fp.to_string())], // undo restores from→to
            });
        }
        if actions.is_empty() {
            let _ = self.graph.connect(fromn, fp, ton, tp);
            return false;
        }
        self.push_edit(EditAction::Compound(actions));
        self.rebuild_after_edit();
        self.io_status = Some("spliced node into the wire".into());
        true
    }

    /// The TypeSpec of a node's port (`input` selects the side). For link-drag-search filtering.
    pub(crate) fn port_type(
        &self,
        node: NodeId,
        port: &str,
        input: bool,
    ) -> Option<octans_core::TypeSpec> {
        let n = self.graph.node(node)?;
        let ports = if input { n.inputs() } else { n.outputs() };
        ports.into_iter().find(|p| p.name == port).map(|p| p.ty)
    }

    /// Does catalog class `c` have a port on `side` (true=input) compatible with `ty`?
    fn class_has_compatible(
        c: &octans_core::NodeClass,
        ty: &octans_core::TypeSpec,
        input: bool,
    ) -> bool {
        if input {
            c.inputs.iter().any(|(_, t, _)| t.compatible_with(ty))
        } else {
            c.outputs.iter().any(|(_, t)| t.compatible_with(ty))
        }
    }

    /// After the add-menu creates a node, wire the pending link-drag to its first compatible port.
    pub(crate) fn auto_connect_pending(&mut self, new_id: NodeId) {
        let Some(pending) = self.pending_wire.take() else {
            return;
        };
        match pending {
            crate::PendingWire::FromOutput(src, sport, _) => {
                // src.output → new node's first compatible input
                if let Some(n) = self.graph.node(new_id) {
                    if let Some(p) = n
                        .inputs()
                        .into_iter()
                        .find(|p| self.graph.can_connect(src, &sport, new_id, p.name).is_ok())
                    {
                        let name = p.name.to_string();
                        self.try_connect(src, &sport, new_id, &name);
                    }
                }
            }
            crate::PendingWire::ToInput(dst, dport, _) => {
                // new node's first compatible output → dst.input
                if let Some(n) = self.graph.node(new_id) {
                    if let Some(p) = n
                        .outputs()
                        .into_iter()
                        .find(|p| self.graph.can_connect(new_id, p.name, dst, &dport).is_ok())
                    {
                        let name = p.name.to_string();
                        self.try_connect(new_id, &name, dst, &dport);
                    }
                }
            }
        }
    }

    /// The right-click-on-a-wire context menu (Blender's link menu): Insert Reroute / Delete Link.
    pub(crate) fn wire_menu_window(&mut self, ctx: &egui::Context) {
        let Some((screen, world, f, fp, t, tp)) = self.wire_menu.clone() else {
            return;
        };
        let mut open = true;
        let mut action: Option<&str> = None;
        egui::Window::new("link")
            .open(&mut open)
            .fixed_pos(screen)
            .collapsible(false)
            .resizable(false)
            .title_bar(false)
            .show(ctx, |ui| {
                ui.set_max_width(160.0);
                if ui.button("＋ insert reroute").clicked() {
                    action = Some("reroute");
                }
                if ui.button("✂ delete link").clicked() {
                    action = Some("delete");
                }
            });
        match action {
            Some("reroute") => {
                self.insert_reroute_on_edge(NodeId(f), &fp, NodeId(t), &tp, world);
                self.wire_menu = None;
            }
            Some("delete") => {
                self.disconnect_edit(NodeId(t), &tp);
                self.wire_menu = None;
            }
            _ if !open => self.wire_menu = None,
            _ => {}
        }
    }

    /// The Shift+A / right-click searchable add-menu — nodes land at the cursor (Blender-style).
    /// When a link-drag opened it (`pending_wire`), the list is filtered to compatible nodes and
    /// the chosen node is auto-wired.
    pub(crate) fn add_menu_window(&mut self, ctx: &egui::Context) {
        let Some((screen, world)) = self.add_menu_at else {
            return;
        };
        // Compatibility filter from the pending wire (if any).
        let filter_ty: Option<(octans_core::TypeSpec, bool)> = match &self.pending_wire {
            // dragged from an output → need a node with a compatible INPUT
            Some(crate::PendingWire::FromOutput(_, _, ty)) => Some((ty.clone(), true)),
            // dragged from an input → need a node with a compatible OUTPUT
            Some(crate::PendingWire::ToInput(_, _, ty)) => Some((ty.clone(), false)),
            None => None,
        };
        // The pick: (type_id, optional (enum field, option)) — the option preset adds e.g. a Math
        // node already in `sin` mode (Blender's search behavior).
        let mut chosen: Option<(&'static str, Option<(&'static str, String)>)> = None;
        let mut open = true;
        let title = if filter_ty.is_some() {
            "add + connect"
        } else {
            "add node"
        };
        egui::Window::new(title)
            .open(&mut open)
            .fixed_pos(screen)
            .collapsible(false)
            .resizable(false)
            .default_width(260.0)
            .show(ctx, |ui| {
                let compatible = |c: &octans_core::NodeClass| -> bool {
                    match &filter_ty {
                        Some((ty, input)) => Self::class_has_compatible(c, ty, *input),
                        None => true,
                    }
                };
                let search = ui.text_edit_singleline(&mut self.add_menu_filter);
                search.request_focus();
                let filter = self.add_menu_filter.to_lowercase();
                if filter.is_empty() && filter_ty.is_none() {
                    // Blender-style nested menu: category ▸ node ▸ (operation). Nodes with an enum
                    // param get a submenu of their operations plus a plain "(default)" entry.
                    for (category, classes) in self.catalog.by_category() {
                        ui.menu_button(category, |ui| {
                            for c in classes {
                                if let Some((field, options)) = c.enums.first() {
                                    let field = *field;
                                    ui.menu_button(&c.display_name, |ui| {
                                        if ui.button("＋ default").clicked() {
                                            chosen = Some((c.type_id, None));
                                            ui.close_menu();
                                        }
                                        ui.separator();
                                        add_op_entries(ui, options, |op| {
                                            chosen = Some((c.type_id, Some((field, op))));
                                        });
                                    });
                                } else if ui.button(&c.display_name).clicked() {
                                    chosen = Some((c.type_id, None));
                                    ui.close_menu();
                                }
                            }
                        });
                    }
                } else {
                    // Searching or link-drag: flat filtered list. A node matches by its own name,
                    // OR (smart-add) by one of its operation options — "sin" → "math · Math (Sin)".
                    egui::ScrollArea::vertical()
                        .max_height(320.0)
                        .show(ui, |ui| {
                            for (category, classes) in self.catalog.by_category() {
                                for c in classes {
                                    if !compatible(c) {
                                        continue;
                                    }
                                    let name_hit = filter.is_empty()
                                        || c.display_name.contains(&filter)
                                        || c.type_id.contains(&filter);
                                    if name_hit {
                                        let label = format!("{category} · {}", c.display_name);
                                        if ui.selectable_label(false, label).clicked() {
                                            chosen = Some((c.type_id, None));
                                        }
                                    }
                                    // operation-preset matches (only when actually searching)
                                    if !filter.is_empty() {
                                        if let Some((field, options)) = c.enums.first() {
                                            let field = *field;
                                            for &op in options {
                                                if op.contains(&filter) {
                                                    let label = format!(
                                                        "{category} · {} ({})",
                                                        c.display_name,
                                                        crate::params::pretty_op(op)
                                                    );
                                                    if ui.selectable_label(false, label).clicked() {
                                                        chosen = Some((
                                                            c.type_id,
                                                            Some((field, op.to_string())),
                                                        ));
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        });
                }
            });
        if let Some((type_id, preset)) = chosen {
            let added = match preset {
                Some((field, op)) => self.add_node_preset(type_id, field, &op),
                None => self.add_node_from_catalog(type_id),
            };
            if let Some(id) = added {
                self.manual_pos.insert(id.0, world);
                self.auto_connect_pending(id);
                self.relayout();
                self.selected = Some(id);
                self.sel_set.clear();
                self.sel_set.insert(id.0);
            }
            self.add_menu_at = None;
            self.pending_wire = None;
        }
        if !open {
            self.add_menu_at = None;
            self.pending_wire = None;
        }
    }
}

/// Render a node's operation options inside its add-menu submenu — grouped into Blender categories
/// (weak headers) for the big math families, else a flat list — calling `pick(op)` on click.
fn add_op_entries(ui: &mut egui::Ui, options: &[&'static str], mut pick: impl FnMut(String)) {
    match crate::params::categorized(options) {
        Some(groups) => {
            for (cat, ops) in groups {
                ui.weak(cat);
                for op in ops {
                    if ui.button(crate::params::pretty_op(&op)).clicked() {
                        pick(op);
                        ui.close_menu();
                    }
                }
            }
        }
        None => {
            for &op in options {
                if ui.button(crate::params::pretty_op(op)).clicked() {
                    pick(op.to_string());
                    ui.close_menu();
                }
            }
        }
    }
}

/// Distance from point `p` to segment `ab` (for detecting a node dropped on a wire).
fn point_seg_dist(p: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len2 = ab.length_sq();
    if len2 <= 1e-6 {
        return (p - a).length();
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    let proj = a + ab * t;
    (p - proj).length()
}

/// The control points of the wire bezier drawn between an output pin `p0` and input pin `p1` —
/// the SINGLE source of truth for both drawing and hit-testing (so the knife cuts the curve the
/// user actually sees, not the straight chord).
pub(crate) fn edge_control_points(p0: Pos2, p1: Pos2, zoom: f32) -> [Pos2; 4] {
    let dx = ((p1.x - p0.x).abs() * 0.5).max(30.0 * zoom);
    [p0, pos2(p0.x + dx, p0.y), pos2(p1.x - dx, p1.y), p1]
}

/// Sample a cubic bezier into `n` straight segments (`n+1` points) for hit-testing.
fn sample_cubic(c: [Pos2; 4], n: usize) -> Vec<Pos2> {
    (0..=n)
        .map(|i| {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            pos2(
                w[0] * c[0].x + w[1] * c[1].x + w[2] * c[2].x + w[3] * c[3].x,
                w[0] * c[0].y + w[1] * c[1].y + w[2] * c[2].y + w[3] * c[3].y,
            )
        })
        .collect()
}

/// Does the polyline `stroke` cross the wire bezier between `p0` and `p1`? Samples the same curve
/// that's drawn and tests each cut segment against each bezier segment.
fn stroke_crosses_edge(stroke: &[Pos2], p0: Pos2, p1: Pos2, zoom: f32) -> bool {
    let curve = sample_cubic(edge_control_points(p0, p1, zoom), 14);
    stroke.windows(2).any(|s| {
        curve
            .windows(2)
            .any(|c| segments_intersect(s[0], s[1], c[0], c[1]))
    })
}

/// Put an interactive widget on the canvas with its text + spacing scaled to `zoom`. `ui.put`
/// forces the widget into a zoom-scaled RECT, but egui widgets still lay out their contents
/// (number/label font, checkbox icon, button padding) at the fixed default style — so at 2× zoom
/// the box grows while the digits stay tiny. Scoping a scaled style makes the contents track the
/// canvas scale. Identity at zoom 1.0.
fn zoomed_widget<R>(ui: &mut egui::Ui, zoom: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.scope(|ui| {
        let s = ui.style_mut();
        for font in s.text_styles.values_mut() {
            font.size = (font.size * zoom).max(4.0);
        }
        s.spacing.interact_size *= zoom;
        s.spacing.button_padding *= zoom;
        s.spacing.icon_width *= zoom;
        s.spacing.icon_width_inner *= zoom;
        s.spacing.icon_spacing *= zoom;
        add(ui)
    })
    .inner
}

/// Do segments p1p2 and p3p4 intersect? (orientation test — for the knife-cut crossing check.)
fn segments_intersect(p1: Pos2, p2: Pos2, p3: Pos2, p4: Pos2) -> bool {
    let d = |a: Pos2, b: Pos2, c: Pos2| (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    let d1 = d(p3, p4, p1);
    let d2 = d(p3, p4, p2);
    let d3 = d(p1, p2, p3);
    let d4 = d(p1, p2, p4);
    ((d1 > 0.0 && d2 < 0.0) || (d1 < 0.0 && d2 > 0.0))
        && ((d3 > 0.0 && d4 < 0.0) || (d3 < 0.0 && d4 > 0.0))
}

/// Where the "template missing" note goes inside an otherwise-empty container.
fn bo_missing(wr: egui::Rect, off: egui::Vec2) -> egui::Pos2 {
    wr.min + off
}

/// Last `.`-segment of a node-type id (`octans.std.threshold` → `threshold`).
fn short(label: &str) -> &str {
    label.rsplit('.').next().unwrap_or(label)
}

/// Blender-style fixed header colors per node category (the 2nd id segment); hash fallback for
/// unknown categories.
pub(crate) fn category_color(cat: &str) -> Color32 {
    match cat {
        "std" => Color32::from_rgb(124, 58, 58), // sources & vision (Blender input red)
        "math" => Color32::from_rgb(54, 84, 124), // converters (blue)
        "vec" => Color32::from_rgb(96, 72, 134), // vectors (purple)
        "image" => Color32::from_rgb(134, 90, 48), // textures (orange)
        "diag" => Color32::from_rgb(104, 104, 44), // observability (olive)
        "track" => Color32::from_rgb(62, 110, 70), // tracking (green)
        "core" => Color32::from_rgb(52, 100, 100), // structural (teal)
        _ => type_color(cat),
    }
}

/// Blender-style fixed socket colors per VALUE type; hash fallback for custom types.
pub(crate) fn value_color(ty_id: &str) -> Color32 {
    match ty_id {
        "octans.f64" | "octans.f32" => Color32::from_rgb(161, 161, 161), // float: gray
        "octans.u8" | "octans.u16" | "octans.u32" | "octans.u64" | "octans.i32" | "octans.i64" => {
            Color32::from_rgb(89, 179, 105)
        } // int: green
        "octans.bool" => Color32::from_rgb(204, 138, 163),               // bool: pink
        "octans.std.image" => Color32::from_rgb(226, 189, 90),           // image: yellow
        "octans.track.pt3" => Color32::from_rgb(140, 100, 220),          // 3d point: purple
        "octans.track.px" => Color32::from_rgb(99, 132, 199),            // 2d pixel: blue
        "octans.track.proj" => Color32::from_rgb(120, 200, 200),         // projection: cyan
        "octans.core.loop_index" => Color32::from_rgb(190, 190, 120),
        _ => type_color(ty_id),
    }
}

/// A stable per-type color (Blender-style socket colors): hash the type label into a hue.
fn type_color(ty: &str) -> Color32 {
    let mut h: u32 = 2166136261;
    for b in ty.bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    let hue = (h % 360) as f32 / 360.0;
    Color32::from(egui::ecolor::Hsva::new(hue, 0.55, 0.85, 1.0))
}

#[cfg(test)]
mod cut_tests {
    use super::*;

    /// A vertical knife stroke drawn across the middle of a left→right wire cuts it; a stroke off
    /// to the side (never crossing the drawn curve) does not.
    #[test]
    fn knife_crosses_the_drawn_bezier_not_the_chord() {
        let p0 = pos2(0.0, 0.0);
        let p1 = pos2(200.0, 40.0);
        // vertical slash near the wire's midpoint (offset off the exact sample vertices)
        let across = [pos2(90.0, -40.0), pos2(90.0, 80.0)];
        assert!(
            stroke_crosses_edge(&across, p0, p1, 1.0),
            "slash cuts the wire"
        );
        // a stroke well below both endpoints never touches the curve
        let miss = [pos2(0.0, 300.0), pos2(200.0, 300.0)];
        assert!(
            !stroke_crosses_edge(&miss, p0, p1, 1.0),
            "far stroke misses"
        );
    }
}
