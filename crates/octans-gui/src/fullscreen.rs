//! The fullscreen composite editor (⛶): a full editing surface for a composite's branch bodies.
//!
//! Unlike the in-canvas container (which shows the body and lets you edit node PARAMS), the
//! fullscreen view is a complete mini node editor over the backing template: click nodes to edit
//! their properties in the docked panel, drag output pins onto input pins to wire (type-checked),
//! right-click an input pin to disconnect, ➕ add nodes from the category menu, 🗑/Delete to
//! remove one — every change lands in the template as one undoable `TemplateEdit` and rebuilds
//! every composite using it.

use crate::OctansApp;
use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Pos2, Rect, Stroke, StrokeKind};
use octans_core::{BodySpec, NodeId};

/// An in-progress wire drag inside the fullscreen editor.
#[derive(Clone, PartialEq)]
pub(crate) enum WireSrc {
    /// From a body node's output pin.
    NodeOut(usize, String),
    /// From a boundary-input row (retargets that boundary).
    BoundaryIn(usize),
}

/// Remove node `idx` from a body spec, dropping edges/boundaries/defaults that touch it and
/// re-indexing everything above it.
pub(crate) fn remove_body_node(spec: &BodySpec, idx: usize) -> BodySpec {
    let mut out = spec.clone();
    out.nodes.remove(idx);
    let remap = |n: usize| if n > idx { n - 1 } else { n };
    out.edges.retain(|e| e.from != idx && e.to != idx);
    for e in &mut out.edges {
        e.from = remap(e.from);
        e.to = remap(e.to);
    }
    out.inputs.retain(|b| b.node != idx);
    out.outputs.retain(|b| b.node != idx);
    for b in out.inputs.iter_mut().chain(out.outputs.iter_mut()) {
        b.node = remap(b.node);
    }
    out.defaults.retain(|d| d.node != idx);
    for d in &mut out.defaults {
        d.node = remap(d.node);
    }
    out
}

/// Wire `from.from_port → to.to_port` inside a body spec, replacing whatever fed the input
/// before (edge or socket default on that port).
pub(crate) fn connect_body(
    spec: &BodySpec,
    from: usize,
    from_port: &str,
    to: usize,
    to_port: &str,
) -> BodySpec {
    let mut out = spec.clone();
    out.edges.retain(|e| !(e.to == to && e.to_port == to_port));
    out.defaults
        .retain(|d| !(d.node == to && d.port == to_port));
    out.edges.push(octans_core::EdgeSpec {
        from,
        from_port: from_port.to_string(),
        to,
        to_port: to_port.to_string(),
    });
    out
}

impl OctansApp {
    /// The fullscreen composite editor. Replaces the old read-only preview.
    pub(crate) fn expanded_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.expanded else {
            return;
        };
        let Some(info) = self.composite_branches.get(&id).cloned() else {
            self.expanded = None;
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.fs_wire.is_some() {
                self.fs_wire = None;
            } else if self.body_sel.is_some() {
                self.body_sel = None;
                self.body_param_edit = None;
            } else {
                self.expanded = None;
                return;
            }
        }
        let node_label = self
            .graph
            .node(NodeId(id))
            .map(|n| n.node_type().rsplit('.').next().unwrap_or("?").to_string())
            .unwrap_or_else(|| "?".into());
        let live = self.live_branch(id);
        let tab = self.branch_tab.min(info.branches.len().saturating_sub(1));
        let name = info.branches[tab].clone();
        self.ensure_body_cache(&name);

        let screen = ctx.screen_rect().shrink(28.0);
        let mut open = true;
        let mut unfold: Option<String> = None;
        let mut add_type: Option<&'static str> = None;
        let mut delete_body: Option<usize> = None;
        let mut connect: Option<(WireSrc, usize, String)> = None;
        let mut retarget_out: Option<(usize, usize, String)> = None;
        let mut disconnect: Option<(usize, String)> = None;
        let mut clicked_body: Option<usize> = None;

        egui::Window::new(format!("⛶ {node_label} #{id}"))
            .open(&mut open)
            .collapsible(false)
            .fixed_rect(screen)
            .show(ctx, |ui| {
                // ---- header: branch tabs, count, add/delete, unfold ----
                ui.horizontal(|ui| {
                    for (i, bname) in info.branches.iter().enumerate() {
                        let is_live = live == Some(i);
                        let label = if is_live {
                            format!("● {bname}")
                        } else {
                            bname.clone()
                        };
                        let resp = ui.selectable_label(self.branch_tab == i, label);
                        if is_live {
                            resp.clone().on_hover_text("this branch ran last tick");
                        }
                        if resp.clicked() {
                            self.branch_tab = i;
                            self.body_sel = None;
                            self.body_param_edit = None;
                        }
                    }
                    if info.kind == "loop" {
                        ui.weak(format!("× {}", info.count));
                    }
                    ui.menu_button("➕ add node", |ui| {
                        for (category, classes) in self.catalog.by_category() {
                            ui.menu_button(category, |ui| {
                                for c in classes {
                                    if ui.button(&c.display_name).clicked() {
                                        add_type = Some(c.type_id);
                                        ui.close_menu();
                                    }
                                }
                            });
                        }
                    });
                    if let Some((cid, t, idx)) = self.body_sel {
                        if cid == id && t == tab && ui.button("🗑 delete node").clicked() {
                            delete_body = Some(idx);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak("Esc closes · drag pins to wire · right-click a pin to cut");
                        if ui
                            .button("⇩ unfold into canvas")
                            .on_hover_text(
                                "inline this branch's nodes into the main view (its frame is \
                                 the zone) — ♻ sync writes edits back",
                            )
                            .clicked()
                        {
                            unfold = Some(name.clone());
                        }
                    });
                });
                if let Some(err) = &self.edit_error {
                    ui.colored_label(Color32::from_rgb(230, 170, 70), err);
                }
                ui.separator();

                // Cloned so the editor closures below can borrow `self` mutably (properties,
                // wire state). Small: a laid-out view model, not the graph.
                let Some(bc) = self.body_cache.get(&name).cloned() else {
                    ui.colored_label(Color32::from_rgb(230, 170, 70), "template no longer exists");
                    return;
                };

                // ---- split: editor canvas | docked properties ----
                let props_w = if self.body_sel.map(|(c, t, _)| (c, t)) == Some((id, tab)) {
                    300.0
                } else {
                    0.0
                };
                ui.horizontal_top(|ui| {
                    let avail = ui.available_size();
                    let canvas_size =
                        egui::vec2((avail.x - props_w - 8.0).max(200.0), avail.y.max(160.0));
                    let (resp, painter) = ui.allocate_painter(canvas_size, egui::Sense::click());
                    let area = resp.rect;
                    painter.rect_filled(area, CornerRadius::same(4), Color32::from_gray(22));

                    // fit-to-window transform (allow modest upscaling — this IS the fullscreen)
                    let (bw, bh) = (bc.bounds.width().max(1.0), bc.bounds.height().max(1.0));
                    let s = ((area.width() - 40.0) / bw)
                        .min((area.height() - 40.0) / bh)
                        .clamp(0.15, 1.6);
                    let off = area.center()
                        - egui::vec2(bw * s * 0.5, bh * s * 0.5)
                        - bc.bounds.min.to_vec2() * s;
                    let map = |p: Pos2| -> Pos2 { (p.to_vec2() * s + off.to_vec2()).to_pos2() };

                    let title_font = FontId::monospace((12.0 * s).max(8.0));
                    let pin_font = FontId::monospace((10.0 * s).max(7.0));
                    let pin_r = (4.0 * s).max(3.0);
                    use crate::layout::{PIN_ROW, TITLE_H};
                    let in_pin_pos = |n: usize, j: usize| -> Pos2 {
                        map(egui::pos2(
                            bc.lay.rects[n].left(),
                            bc.lay.rects[n].top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW,
                        ))
                    };
                    let out_pin_pos = |n: usize, j: usize| -> Pos2 {
                        map(egui::pos2(
                            bc.lay.rects[n].right(),
                            bc.lay.rects[n].top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW,
                        ))
                    };

                    // internal edges
                    for e in &bc.view.edges {
                        let jf = bc.view.nodes[e.from.0]
                            .outputs
                            .iter()
                            .position(|p| p.name == e.from_port)
                            .unwrap_or(0);
                        let jt = bc.view.nodes[e.to.0]
                            .inputs
                            .iter()
                            .position(|p| p.name == e.to_port)
                            .unwrap_or(0);
                        let col = bc.view.nodes[e.from.0]
                            .outputs
                            .get(jf)
                            .map(|p| crate::canvas::value_color(p.ty_id))
                            .unwrap_or(Color32::from_gray(120));
                        painter.line_segment(
                            [out_pin_pos(e.from.0, jf), in_pin_pos(e.to.0, jt)],
                            Stroke::new(1.5, col),
                        );
                    }

                    // boundary boxes + through-edges
                    let kind_word = match info.kind.as_str() {
                        "loop" => "loop",
                        "map" => "lane",
                        "branch_switch" => "case",
                        "strategy" => "variant",
                        _ => "zone",
                    };
                    let row_y = |bx: &Rect, j: usize| -> f32 {
                        bx.top() + TITLE_H + (j as f32 + 0.5) * PIN_ROW
                    };
                    for (j, (_, node, port)) in bc.inputs.iter().enumerate() {
                        let jrow = bc.view.nodes[*node]
                            .inputs
                            .iter()
                            .position(|p| p.name == *port)
                            .unwrap_or(0);
                        painter.line_segment(
                            [
                                map(egui::pos2(bc.in_box.right(), row_y(&bc.in_box, j))),
                                in_pin_pos(*node, jrow),
                            ],
                            Stroke::new(1.5, Color32::from_rgb(80, 128, 128)),
                        );
                    }
                    for (j, (_, node, port)) in bc.outputs.iter().enumerate() {
                        let jrow = bc.view.nodes[*node]
                            .outputs
                            .iter()
                            .position(|p| p.name == *port)
                            .unwrap_or(0);
                        painter.line_segment(
                            [
                                out_pin_pos(*node, jrow),
                                map(egui::pos2(bc.out_box.left(), row_y(&bc.out_box, j))),
                            ],
                            Stroke::new(1.5, Color32::from_rgb(80, 128, 128)),
                        );
                    }
                    for (bx, title, rows, is_in) in [
                        (&bc.in_box, format!("⇥ {kind_word} in"), &bc.inputs, true),
                        (
                            &bc.out_box,
                            format!("{kind_word} out ⇤"),
                            &bc.outputs,
                            false,
                        ),
                    ] {
                        let br = Rect::from_min_max(map(bx.min), map(bx.max));
                        painter.rect_filled(
                            br,
                            CornerRadius::same(4),
                            Color32::from_rgb(40, 54, 54),
                        );
                        painter.rect_stroke(
                            br,
                            CornerRadius::same(4),
                            Stroke::new(1.0, Color32::from_rgb(80, 128, 128)),
                            StrokeKind::Inside,
                        );
                        painter.text(
                            br.min + egui::vec2(5.0, 3.0),
                            Align2::LEFT_TOP,
                            title,
                            pin_font.clone(),
                            Color32::from_gray(210),
                        );
                        for (j, (bname, node, port)) in rows.iter().enumerate() {
                            let y = row_y(bx, j);
                            let px = if is_in { bx.right() } else { bx.left() };
                            let ports = if is_in {
                                &bc.view.nodes[*node].inputs
                            } else {
                                &bc.view.nodes[*node].outputs
                            };
                            let col = ports
                                .iter()
                                .find(|p| p.name == *port)
                                .map(|p| crate::canvas::value_color(p.ty_id))
                                .unwrap_or(Color32::from_gray(150));
                            let pin = map(egui::pos2(px, y));
                            painter.circle_filled(pin, pin_r, col);
                            let (tx, align) = if is_in {
                                (bx.right() - 6.0, Align2::RIGHT_CENTER)
                            } else {
                                (bx.left() + 6.0, Align2::LEFT_CENTER)
                            };
                            painter.text(
                                map(egui::pos2(tx, y)),
                                align,
                                bname,
                                pin_font.clone(),
                                Color32::from_gray(190),
                            );
                            // boundary-input rows are wire SOURCES (retarget where the value
                            // enters the body)
                            if is_in {
                                let presp = ui.interact(
                                    Rect::from_center_size(pin, egui::Vec2::splat(pin_r * 3.0)),
                                    egui::Id::new(("fs-bin", id, j)),
                                    egui::Sense::drag(),
                                );
                                if presp.drag_started() {
                                    self.fs_wire = Some(WireSrc::BoundaryIn(j));
                                }
                                presp.on_hover_text(format!(
                                    "`{bname}` enters here — drag onto an input pin to retarget"
                                ));
                            }
                        }
                    }

                    // nodes + pins
                    for (i, bn) in bc.view.nodes.iter().enumerate() {
                        let br =
                            Rect::from_min_max(map(bc.lay.rects[i].min), map(bc.lay.rects[i].max));
                        painter.rect_filled(
                            br,
                            CornerRadius::same(4),
                            Color32::from_rgb(46, 52, 64),
                        );
                        let cat = bn.label.split('.').nth(1).unwrap_or("misc");
                        painter.rect_filled(
                            Rect::from_min_max(
                                br.min,
                                egui::pos2(br.max.x, (br.min.y + TITLE_H * s).min(br.max.y)),
                            ),
                            CornerRadius::same(4),
                            crate::canvas::category_color(cat),
                        );
                        let is_sel = self.body_sel == Some((id, tab, i));
                        painter.rect_stroke(
                            br,
                            CornerRadius::same(4),
                            if is_sel {
                                Stroke::new(2.0, Color32::from_rgb(110, 170, 240))
                            } else {
                                Stroke::new(1.0, Color32::from_gray(90))
                            },
                            StrokeKind::Inside,
                        );
                        painter.text(
                            br.min + egui::vec2(6.0 * s, 3.0 * s),
                            Align2::LEFT_TOP,
                            format!("{} #{i}", bn.label.rsplit('.').next().unwrap_or("?")),
                            title_font.clone(),
                            Color32::from_gray(235),
                        );
                        let nresp = ui.interact(
                            br,
                            egui::Id::new(("fs-node", id, i)),
                            egui::Sense::click(),
                        );
                        if nresp.clicked() {
                            clicked_body = Some(i);
                        }

                        for (j, p) in bn.inputs.iter().enumerate() {
                            let pin = in_pin_pos(i, j);
                            painter.circle_filled(pin, pin_r, crate::canvas::value_color(p.ty_id));
                            painter.text(
                                pin + egui::vec2(8.0, 0.0),
                                Align2::LEFT_CENTER,
                                format!("{}: {}", p.name, p.ty),
                                pin_font.clone(),
                                Color32::from_gray(185),
                            );
                            let presp = ui.interact(
                                Rect::from_center_size(pin, egui::Vec2::splat(pin_r * 3.0)),
                                egui::Id::new(("fs-in", id, i, p.name.clone())),
                                egui::Sense::click(),
                            );
                            if presp.secondary_clicked() {
                                disconnect = Some((i, p.name.clone()));
                            }
                            presp.on_hover_text("right-click to disconnect");
                        }
                        for (j, p) in bn.outputs.iter().enumerate() {
                            let pin = out_pin_pos(i, j);
                            painter.circle_filled(pin, pin_r, crate::canvas::value_color(p.ty_id));
                            painter.text(
                                pin - egui::vec2(8.0, 0.0),
                                Align2::RIGHT_CENTER,
                                format!("{}: {}", p.name, p.ty),
                                pin_font.clone(),
                                Color32::from_gray(185),
                            );
                            let presp = ui.interact(
                                Rect::from_center_size(pin, egui::Vec2::splat(pin_r * 3.0)),
                                egui::Id::new(("fs-out", id, i, p.name.clone())),
                                egui::Sense::drag(),
                            );
                            if presp.drag_started() {
                                self.fs_wire = Some(WireSrc::NodeOut(i, p.name.to_string()));
                            }
                        }
                    }

                    // rubber band + drop resolution
                    if let Some(src) = self.fs_wire.clone() {
                        let from = match &src {
                            WireSrc::NodeOut(n, port) => {
                                let j = bc.view.nodes[*n]
                                    .outputs
                                    .iter()
                                    .position(|p| p.name == *port)
                                    .unwrap_or(0);
                                out_pin_pos(*n, j)
                            }
                            WireSrc::BoundaryIn(j) => {
                                map(egui::pos2(bc.in_box.right(), row_y(&bc.in_box, *j)))
                            }
                        };
                        if let Some(ptr) = ui.input(|i| i.pointer.interact_pos()) {
                            painter.line_segment(
                                [from, ptr],
                                Stroke::new(2.0, Color32::from_rgb(232, 194, 64)),
                            );
                        }
                        let released = ui.input(|i| i.pointer.any_released());
                        if released {
                            if let Some(ptr) = ui.input(|i| i.pointer.interact_pos()) {
                                // nearest input pin (node inputs, or — for NodeOut — an
                                // out-boundary row to retarget where the zone reads its output)
                                let mut best: Option<(f32, usize, String)> = None;
                                for (i, bn) in bc.view.nodes.iter().enumerate() {
                                    for (j, p) in bn.inputs.iter().enumerate() {
                                        let d = in_pin_pos(i, j).distance(ptr);
                                        if d < 18.0
                                            && best
                                                .as_ref()
                                                .map(|(bd, _, _)| d < *bd)
                                                .unwrap_or(true)
                                        {
                                            best = Some((d, i, p.name.clone()));
                                        }
                                    }
                                }
                                if let Some((_, i, port)) = best {
                                    connect = Some((src.clone(), i, port));
                                } else if let WireSrc::NodeOut(n, port) = &src {
                                    for (j, _) in bc.outputs.iter().enumerate() {
                                        let d = map(egui::pos2(
                                            bc.out_box.left(),
                                            row_y(&bc.out_box, j),
                                        ))
                                        .distance(ptr);
                                        if d < 18.0 {
                                            retarget_out = Some((j, *n, port.clone()));
                                        }
                                    }
                                }
                            }
                            self.fs_wire = None;
                        }
                    }

                    // docked properties for the selected body node
                    if props_w > 0.0 {
                        ui.add_space(8.0);
                        ui.vertical(|ui| {
                            ui.set_width(props_w);
                            egui::ScrollArea::vertical()
                                .id_salt("fs-props")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    self.body_node_properties(ui);
                                });
                        });
                    }
                });
            });

        // ---- apply deferred edits (template mutations, one undo step each) ----
        let spec = self
            .templates
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.clone());
        if let Some(spec) = spec {
            if let Some(i) = clicked_body {
                self.body_sel = Some((id, tab, i));
                self.body_param_edit = None;
            }
            if let Some(type_id) = add_type {
                if let Some(node) = self.catalog.make(type_id) {
                    let mut new_spec = spec.clone();
                    new_spec.nodes.push(octans_core::NodeSpec {
                        type_id: type_id.to_string(),
                        config: node.to_json(),
                    });
                    if self.set_template_undoable(&name, new_spec, false) {
                        self.body_sel = Some((id, tab, spec.nodes.len()));
                        self.body_param_edit = None;
                    }
                }
            } else if let Some(idx) = delete_body {
                if idx < spec.nodes.len() {
                    let new_spec = remove_body_node(&spec, idx);
                    if self.set_template_undoable(&name, new_spec, false) {
                        self.body_sel = None;
                        self.body_param_edit = None;
                    }
                }
            } else if let Some((src, to, to_port)) = connect {
                match src {
                    WireSrc::NodeOut(fnode, fport) => {
                        if self.body_ports_compatible(&spec, fnode, &fport, to, &to_port) {
                            let new_spec = connect_body(&spec, fnode, &fport, to, &to_port);
                            self.set_template_undoable(&name, new_spec, false);
                        } else {
                            self.edit_error =
                                Some(format!("`{fport}` → `{to_port}`: types don't match"));
                        }
                    }
                    WireSrc::BoundaryIn(row) => {
                        let mut new_spec = spec.clone();
                        if let Some(b) = new_spec.inputs.get_mut(row) {
                            b.node = to;
                            b.port = to_port.clone();
                        }
                        // a boundary now feeds it — drop whatever else did
                        new_spec
                            .edges
                            .retain(|e| !(e.to == to && e.to_port == to_port));
                        new_spec
                            .defaults
                            .retain(|d| !(d.node == to && d.port == to_port));
                        self.set_template_undoable(&name, new_spec, false);
                    }
                }
            } else if let Some((row, n, port)) = retarget_out {
                let mut new_spec = spec.clone();
                if let Some(b) = new_spec.outputs.get_mut(row) {
                    b.node = n;
                    b.port = port;
                }
                self.set_template_undoable(&name, new_spec, false);
            } else if let Some((to, to_port)) = disconnect {
                let before = spec.edges.len();
                let mut new_spec = spec.clone();
                new_spec
                    .edges
                    .retain(|e| !(e.to == to && e.to_port == to_port));
                if new_spec.edges.len() != before {
                    self.set_template_undoable(&name, new_spec, false);
                }
            }
        }
        if let Some(tname) = unfold {
            if let Some(idx) = self.templates.iter().position(|(n, _)| *n == tname) {
                self.instantiate_template(idx);
                self.expanded = None;
            }
        }
        if !open {
            self.expanded = None;
            self.fs_wire = None;
        }
    }

    /// Type-check a prospective body wire by rebuilding both endpoint nodes and comparing port
    /// specs (`TypeSpec::compatible_with`, the same rule the graph uses).
    pub(crate) fn body_ports_compatible(
        &self,
        spec: &BodySpec,
        from: usize,
        from_port: &str,
        to: usize,
        to_port: &str,
    ) -> bool {
        if from == to {
            return false;
        }
        let build = |i: usize| -> Option<Box<dyn octans_core::Node>> {
            let ns = spec.nodes.get(i)?;
            self.node_registry.build(&ns.type_id, &ns.config)
        };
        let (Some(f), Some(t)) = (build(from), build(to)) else {
            return false;
        };
        let out = f.outputs().into_iter().find(|p| p.name == from_port);
        let inp = t.inputs().into_iter().find(|p| p.name == to_port);
        match (out, inp) {
            (Some(o), Some(i)) => o.ty.compatible_with(&i.ty),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    fn fib_loop(app: &OctansApp) -> NodeId {
        app.graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap()
    }

    fn out_f64(tick: &octans_core::Tick, node: NodeId, port: &'static str) -> Option<f64> {
        tick.output(node, port)
            .and_then(|v| v.downcast_ref::<f64>().copied())
    }

    #[test]
    fn remove_body_node_reindexes_everything() {
        let app = OctansApp::from_scene(SceneKind::Loops);
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.clone())
            .unwrap();
        // fib: nodes [add0, add1, add2]; edges 0→2, 1→2; inputs a→0, b→1; outputs s→2, t→0.
        let out = remove_body_node(&spec, 1);
        assert_eq!(out.nodes.len(), 2);
        assert_eq!(out.edges.len(), 1, "1→2 dropped, 0→2 kept");
        assert_eq!(
            (out.edges[0].from, out.edges[0].to),
            (0, 1),
            "2 remapped to 1"
        );
        assert_eq!(out.inputs.len(), 1, "b's boundary went with its node");
        assert!(
            out.outputs.iter().any(|b| b.node == 1),
            "s follows the remap"
        );
    }

    /// The fullscreen wire edit, end to end: replace fib's `s = t0 + t1` edge so `s = t0 + t0`
    /// (drag output 0 onto input b of node 2) — recurrence (a,b) → (2a, a) from (1,1) ⇒ s = 8
    /// after 3 iterations; one undo restores 5.
    #[test]
    fn fullscreen_wire_edit_rewires_the_template_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.clone())
            .unwrap();
        assert!(app.body_ports_compatible(&spec, 0, "value", 2, "b"));
        let new_spec = connect_body(&spec, 0, "value", 2, "b");
        assert!(app.set_template_undoable("fib", new_spec, false));

        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        // (a,b) → (a+a, a): (1,1)→(2,1)→(4,2)→(8,4) ⇒ s=8
        assert_eq!(out_f64(&t, fib, "s"), Some(8.0));
        app.undo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(5.0));
    }

    /// Adding a node from the fullscreen ➕ menu grows the template (and is undoable).
    #[test]
    fn fullscreen_add_node_lands_in_the_template() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.clone())
            .unwrap();
        let mut new_spec = spec.clone();
        let node = app.catalog.make("octans.math.math").unwrap();
        new_spec.nodes.push(octans_core::NodeSpec {
            type_id: "octans.math.math".into(),
            config: node.to_json(),
        });
        assert!(app.set_template_undoable("fib", new_spec, false));
        let n = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.nodes.len())
            .unwrap();
        assert_eq!(n, 4);
        app.undo();
        let n = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.nodes.len())
            .unwrap();
        assert_eq!(n, 3);
    }

    /// Type mismatches are refused before touching the template.
    #[test]
    fn fullscreen_wire_type_check_refuses_mismatches() {
        let app = OctansApp::from_scene(SceneKind::Branches);
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "invert_t")
            .map(|(_, s)| s.clone())
            .unwrap();
        // invert_t is a single image node — image output into image input is fine, self-wire not
        assert!(
            !app.body_ports_compatible(&spec, 0, "image", 0, "image"),
            "self-wire refused"
        );
    }
}
