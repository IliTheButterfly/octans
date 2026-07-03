//! Recursive group/loop editing — Blender's "Tab into a node group".
//!
//! Instead of a separate fullscreen editor, entering a composite (Loop/Map/Strategy/BranchSwitch/
//! Group) swaps the *whole* editing document — graph, view, camera, selection, per-node state,
//! undo — to a live graph built from that composite's backing template. Every normal tool then
//! edits the body with the exact behaviour of the top level. A breadcrumb climbs back out; on
//! exit the edited body is captured back into the template (undoably) and every composite using
//! it rebuilds. Nesting is arbitrary depth.

use crate::history::EditAction;
use crate::{Camera, CompositeInfo, OctansApp};
use eframe::egui;
use octans_core::{
    BodySpec, BoundarySpec, DefaultSpec, EdgeSpec, GraphSpec, Mira, NodeId, NodeSpec, Registry,
    StrategyHandle, TOMBSTONE_TYPE,
};
use std::collections::{HashMap, HashSet};

/// A movable interface box (Blender's Group Input / Group Output node): a labeled box at a world
/// position holding a subset of the boundary ports (by index into the level's inputs/outputs).
/// One box = all ports stacked; split ports into more boxes to scatter them near their use.
pub(crate) struct IfaceBox {
    pub(crate) pos: egui::Pos2,
    pub(crate) ports: Vec<usize>,
}

/// One saved editing level (the parent document while you edit a child body).
pub(crate) struct EditLevel {
    /// The template this level's child body writes back into.
    pub(crate) template_name: String,
    /// The child template's boundary contract (editable via the interface panel while inside).
    pub(crate) orig_inputs: Vec<BoundarySpec>,
    pub(crate) orig_outputs: Vec<BoundarySpec>,
    /// The parent composite node id we descended from (its ports = these boundaries).
    pub(crate) composite_id: usize,
    /// Boundary renames made inside this body, to migrate the parent composite's wires on exit.
    pub(crate) renames: Vec<(bool, String, String)>,
    /// Movable Group-Input / Group-Output boxes (lazily initialized to one box each).
    pub(crate) in_boxes: Vec<IfaceBox>,
    pub(crate) out_boxes: Vec<IfaceBox>,
    /// A human label for the breadcrumb (the composite kind + template name).
    pub(crate) crumb: String,

    graph: octans_core::Graph,
    engine: Option<Mira>,
    compile_error: Option<String>,
    view: crate::model::ViewGraph,
    layout: crate::layout::Layout,
    camera: Camera,
    selected: Option<NodeId>,
    sel_set: HashSet<usize>,
    manual_pos: HashMap<usize, egui::Pos2>,
    strategies: Vec<(NodeId, StrategyHandle)>,
    composite_branches: HashMap<usize, CompositeInfo>,
    group_frames: Vec<(String, Vec<usize>)>,
    branch_tab_of: HashMap<usize, usize>,
    collapsed: HashSet<usize>,
    node_colors: HashMap<usize, [u8; 3]>,
    node_labels: HashMap<usize, String>,
    node_collapsed: HashSet<usize>,
    previewed: HashSet<usize>,
    undo_stack: Vec<EditAction>,
    redo_stack: Vec<EditAction>,
}

impl OctansApp {
    /// A fresh type registry matching the app's node set (mirrors load_graph).
    fn body_registry() -> Registry {
        let mut reg = Registry::new();
        octans_core::register_primitives(&mut reg);
        octans_nodes::register_node_types(&mut reg);
        octans_nodes::register_tracking_types(&mut reg);
        reg
    }

    /// Build a live editable `Graph` from a template body (plain nodes + reroute + defaults).
    /// Nested composites in a body aren't representable (they serialize null config), so a body
    /// is plain — exactly what `GroupTemplate::from_spec` also assumes.
    fn build_body_graph(&self, spec: &BodySpec) -> Option<octans_core::Graph> {
        let gspec = GraphSpec {
            nodes: spec.nodes.clone(),
            edges: spec.edges.clone(),
            defaults: spec.defaults.clone(),
            portals: Vec::new(),
        };
        gspec.build(Self::body_registry(), &self.node_registry).ok()
    }

    /// Enter (Tab into) the composite node `id`: swap the document to its selected branch's body.
    pub(crate) fn enter_composite(&mut self, id: usize) {
        let Some(info) = self.composite_branches.get(&id).cloned() else {
            return;
        };
        let tab = self
            .branch_tab_of
            .get(&id)
            .copied()
            .unwrap_or(0)
            .min(info.branches.len().saturating_sub(1));
        let Some(name) = info.branches.get(tab).cloned() else {
            return;
        };
        let Some(spec) = self
            .templates
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.clone())
        else {
            self.edit_error = Some(format!("template `{name}` no longer exists"));
            return;
        };
        let Some(child) = self.build_body_graph(&spec) else {
            self.edit_error = Some(format!("can't open `{name}` for editing (bad body)"));
            return;
        };
        let crumb = format!("{} {name}", crate::containers::kind_icon(&info.kind));

        // Swap the parent document out into a saved level; install the child document.
        let level = EditLevel {
            template_name: name,
            orig_inputs: spec.inputs.clone(),
            orig_outputs: spec.outputs.clone(),
            composite_id: id,
            renames: Vec::new(),
            in_boxes: Vec::new(),
            out_boxes: Vec::new(),
            crumb,
            graph: std::mem::replace(&mut self.graph, child),
            engine: self.engine.take(),
            compile_error: self.compile_error.take(),
            view: std::mem::take(&mut self.view),
            layout: std::mem::replace(
                &mut self.layout,
                crate::layout::Layout {
                    rects: Vec::new(),
                    levels: Vec::new(),
                },
            ),
            camera: std::mem::take(&mut self.camera),
            selected: self.selected.take(),
            sel_set: std::mem::take(&mut self.sel_set),
            manual_pos: std::mem::take(&mut self.manual_pos),
            strategies: std::mem::take(&mut self.strategies),
            composite_branches: std::mem::take(&mut self.composite_branches),
            group_frames: std::mem::take(&mut self.group_frames),
            branch_tab_of: std::mem::take(&mut self.branch_tab_of),
            collapsed: std::mem::take(&mut self.collapsed),
            node_colors: std::mem::take(&mut self.node_colors),
            node_labels: std::mem::take(&mut self.node_labels),
            node_collapsed: std::mem::take(&mut self.node_collapsed),
            previewed: std::mem::take(&mut self.previewed),
            undo_stack: std::mem::take(&mut self.undo_stack),
            redo_stack: std::mem::take(&mut self.redo_stack),
        };
        self.edit_stack.push(level);
        self.body_cache.clear();
        self.containers.clear();
        self.reset_nav_transient();
        self.rebuild_after_edit();
        self.fit_view();
    }

    /// Capture the current (child) graph back into a `BodySpec`, re-indexing around tombstones
    /// and preserving the template's original boundary contract (dropping boundaries whose node
    /// was deleted).
    fn graph_to_body(&self, orig_in: &[BoundarySpec], orig_out: &[BoundarySpec]) -> BodySpec {
        let mut remap: HashMap<usize, usize> = HashMap::new();
        let mut nodes: Vec<NodeSpec> = Vec::new();
        for (id, node) in self.graph.nodes() {
            if node.node_type() == TOMBSTONE_TYPE {
                continue;
            }
            remap.insert(id.0, nodes.len());
            nodes.push(NodeSpec {
                type_id: node.node_type().to_string(),
                config: node.to_json(),
            });
        }
        let edges: Vec<EdgeSpec> = self
            .graph
            .edges()
            .filter_map(|e| {
                Some(EdgeSpec {
                    from: *remap.get(&e.from.0)?,
                    from_port: e.from_port.to_string(),
                    to: *remap.get(&e.to.0)?,
                    to_port: e.to_port.to_string(),
                })
            })
            .collect();
        let mut defaults: Vec<DefaultSpec> = Vec::new();
        for (id, node) in self.graph.nodes() {
            let Some(&local) = remap.get(&id.0) else {
                continue;
            };
            for p in node.inputs() {
                if let Some(value) = self.socket_json(id, p.name) {
                    defaults.push(DefaultSpec {
                        node: local,
                        port: p.name.to_string(),
                        value,
                    });
                }
            }
        }
        let keep = |bs: &[BoundarySpec]| -> Vec<BoundarySpec> {
            bs.iter()
                .filter_map(|b| {
                    remap.get(&b.node).map(|&l| BoundarySpec {
                        name: b.name.clone(),
                        node: l,
                        port: b.port.clone(),
                    })
                })
                .collect()
        };
        BodySpec {
            nodes,
            edges,
            inputs: keep(orig_in),
            outputs: keep(orig_out),
            defaults,
        }
    }

    /// Exit one level (Tab out / breadcrumb): write the edited body back into its template
    /// (undoably, rebuilding every composite using it), then restore the parent document.
    pub(crate) fn pop_level(&mut self) {
        let Some(level) = self.edit_stack.pop() else {
            return;
        };
        let spec = self.graph_to_body(&level.orig_inputs, &level.orig_outputs);
        let name = level.template_name.clone();

        // Restore the parent document.
        self.graph = level.graph;
        self.engine = level.engine;
        self.compile_error = level.compile_error;
        self.view = level.view;
        self.layout = level.layout;
        self.camera = level.camera;
        self.selected = level.selected;
        self.sel_set = level.sel_set;
        self.manual_pos = level.manual_pos;
        self.strategies = level.strategies;
        self.composite_branches = level.composite_branches;
        self.group_frames = level.group_frames;
        self.branch_tab_of = level.branch_tab_of;
        self.collapsed = level.collapsed;
        self.node_colors = level.node_colors;
        self.node_labels = level.node_labels;
        self.node_collapsed = level.node_collapsed;
        self.previewed = level.previewed;
        self.undo_stack = level.undo_stack;
        self.redo_stack = level.redo_stack;
        self.body_cache.clear();
        self.containers.clear();
        self.reset_nav_transient();

        // Write the edited body back (validates + rebuilds composites + records a TemplateEdit),
        // but only if it actually changed — a no-op enter→exit must not touch undo/redo history.
        match self.templates.iter().find(|(n, _)| *n == name) {
            Some((_, cur)) => {
                let unchanged = serde_json::to_value(cur).ok() == serde_json::to_value(&spec).ok();
                if !unchanged {
                    self.set_template_undoable(&name, spec, false);
                }
            }
            None => self.templates.push((name, spec)),
        }
        // Interface renames made inside the body change the composite node's port names, which
        // would orphan the parent's wires — migrate them to the new names, then prune anything
        // left dangling (e.g. a removed boundary).
        for (is_input, old, new) in &level.renames {
            self.migrate_composite_edge(level.composite_id, *is_input, old, new);
        }
        if !level.renames.is_empty() {
            let _ = self.graph.prune_orphan_edges(NodeId(level.composite_id));
        }
        self.rebuild_after_edit();
    }

    /// Draw the movable Group-Input / Group-Output boxes for the body being edited: each box is
    /// draggable, wired to the inner ports its boundaries map to, and clicking one opens the
    /// interface editor. Lazily initialized to one in-box + one out-box flanking the body.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_interface_boxes(
        &mut self,
        ui: &mut egui::Ui,
        painter: &egui::Painter,
        origin: egui::Pos2,
        cam: Camera,
        in_pin: &HashMap<(usize, String), egui::Pos2>,
        out_pin: &HashMap<(usize, String), egui::Pos2>,
    ) {
        use eframe::egui::{Align2, Color32, CornerRadius, FontId, Stroke, StrokeKind};
        if self.edit_stack.is_empty() {
            return;
        }
        // Lazy init: place one box each, flanking the body bounds.
        let mut bounds: Option<egui::Rect> = None;
        for r in &self.layout.rects {
            bounds = Some(bounds.map_or(*r, |b| b.union(*r)));
        }
        let b = bounds.unwrap_or(egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(200.0, 120.0),
        ));
        {
            let level = self.edit_stack.last_mut().unwrap();
            if level.in_boxes.is_empty() && !level.orig_inputs.is_empty() {
                level.in_boxes.push(IfaceBox {
                    pos: egui::pos2(b.min.x - 190.0, b.min.y),
                    ports: (0..level.orig_inputs.len()).collect(),
                });
            }
            if level.out_boxes.is_empty() && !level.orig_outputs.is_empty() {
                level.out_boxes.push(IfaceBox {
                    pos: egui::pos2(b.max.x + 60.0, b.min.y),
                    ports: (0..level.orig_outputs.len()).collect(),
                });
            }
        }

        let zoom = cam.zoom;
        let sel = self.iface_selected;
        let edge = if sel {
            crate::theme::ACCENT
        } else {
            Color32::from_rgb(90, 150, 150)
        };
        let title_font = FontId::monospace((11.0 * zoom).max(8.0));
        let row_h = 18.0;
        let title_h = 20.0;
        let box_w = 132.0;
        let mut clicked = false;

        // Collect (box side, box index, delta) drag to apply after the immutable-ish draw.
        let mut drags: Vec<(bool, usize, egui::Vec2)> = Vec::new();
        // Boundary-port pins `(is_input, boundary idx, screen pos)` — interacted AFTER the box
        // move-interacts so a wire-drag off a pin wins over dragging the whole box.
        let mut pin_hits: Vec<(bool, usize, egui::Pos2)> = Vec::new();
        let level = self.edit_stack.last().unwrap();
        for (is_in, boxes) in [(true, &level.in_boxes), (false, &level.out_boxes)] {
            let bnd = if is_in {
                &level.orig_inputs
            } else {
                &level.orig_outputs
            };
            for (bi, bx) in boxes.iter().enumerate() {
                let h = title_h + bx.ports.len().max(1) as f32 * row_h + 6.0;
                let wr = egui::Rect::from_min_size(bx.pos, egui::vec2(box_w, h));
                let r = cam.to_screen_rect(wr, origin);
                painter.rect_filled(r, CornerRadius::same(5), Color32::from_rgb(40, 54, 54));
                painter.rect_stroke(
                    r,
                    CornerRadius::same(5),
                    Stroke::new(if sel { 1.5 } else { 1.0 }, edge),
                    StrokeKind::Inside,
                );
                painter.text(
                    r.min + egui::vec2(6.0, 3.0),
                    Align2::LEFT_TOP,
                    if is_in {
                        "⇥ group in"
                    } else {
                        "group out ⇥"
                    },
                    title_font.clone(),
                    Color32::from_gray(205),
                );
                for (row, &pidx) in bx.ports.iter().enumerate() {
                    let Some(bspec) = bnd.get(pidx) else { continue };
                    let wy = bx.pos.y + title_h + (row as f32 + 0.5) * row_h;
                    // pin on the right (in-box: outputs into the body) or left (out-box).
                    let px = if is_in { bx.pos.x + box_w } else { bx.pos.x };
                    let pin = cam.to_screen(egui::pos2(px, wy), origin);
                    painter.circle_filled(pin, (3.5 * zoom).max(2.0), edge);
                    pin_hits.push((is_in, pidx, pin));
                    let (tx, align) = if is_in {
                        (bx.pos.x + box_w - 8.0, Align2::RIGHT_CENTER)
                    } else {
                        (bx.pos.x + 8.0, Align2::LEFT_CENTER)
                    };
                    painter.text(
                        cam.to_screen(egui::pos2(tx, wy), origin),
                        align,
                        &bspec.name,
                        title_font.clone(),
                        Color32::from_gray(210),
                    );
                    // connector to the inner port this boundary maps to
                    let inner = if is_in {
                        in_pin.get(&(bspec.node, bspec.port.clone()))
                    } else {
                        out_pin.get(&(bspec.node, bspec.port.clone()))
                    };
                    if let Some(&ip) = inner {
                        // Match the canvas edge style: a horizontal-tangent cubic bezier from the
                        // output pin (p0) to the input pin (p1), not a straight segment.
                        let (p0, p1) = if is_in { (pin, ip) } else { (ip, pin) };
                        let dx = ((p1.x - p0.x).abs() * 0.5).max(30.0 * zoom);
                        painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
                            [
                                p0,
                                egui::pos2(p0.x + dx, p0.y),
                                egui::pos2(p1.x - dx, p1.y),
                                p1,
                            ],
                            false,
                            Color32::TRANSPARENT,
                            Stroke::new(1.5, edge),
                        ));
                    }
                }
                let resp = ui.interact(
                    r,
                    egui::Id::new(("iface-box", is_in, bi)),
                    egui::Sense::click_and_drag(),
                );
                if resp.dragged() {
                    drags.push((is_in, bi, resp.drag_delta()));
                }
                if resp.clicked() {
                    clicked = true;
                }
                resp.on_hover_text("group interface — drag to move, click to edit its ports");
            }
        }
        // Apply drags + selection after the borrow ends.
        if !drags.is_empty() {
            let level = self.edit_stack.last_mut().unwrap();
            for (is_in, bi, d) in drags {
                let boxes = if is_in {
                    &mut level.in_boxes
                } else {
                    &mut level.out_boxes
                };
                if let Some(bx) = boxes.get_mut(bi) {
                    bx.pos += d / zoom;
                }
            }
        }
        if clicked {
            self.iface_selected = true;
            self.selected = None;
            self.sel_set.clear();
            self.body_sel = None;
        }

        // Wire-drag off a boundary pin to REBIND which inner (node, port) it maps to — the
        // Blender "reroute the group I/O" gesture. Drag from a Group-Input pin and drop on an
        // inner node's input; drag from a Group-Output pin and drop on an inner node's output.
        // Registered here (after the box move-interacts) so a pin drag wins over moving the box.
        let reach = 16.0 * zoom.max(0.6);
        let mut rebind: Option<(bool, usize, usize, String)> = None;
        for (is_in, pidx, pin) in pin_hits {
            let hit = egui::Rect::from_center_size(pin, egui::Vec2::splat((10.0 * zoom).max(7.0)));
            let resp = ui.interact(
                hit,
                egui::Id::new(("iface-pin", is_in, pidx)),
                egui::Sense::drag(),
            );
            if resp.dragged() {
                if let Some(cur) = resp.interact_pointer_pos() {
                    painter.line_segment([pin, cur], egui::Stroke::new(2.0, edge));
                }
            }
            if resp.drag_stopped() {
                if let Some(cur) = resp.interact_pointer_pos() {
                    // An input boundary rebinds onto an inner INPUT pin; an output boundary onto
                    // an inner OUTPUT pin. Pick the nearest within reach.
                    let map = if is_in { in_pin } else { out_pin };
                    let best = map
                        .iter()
                        .map(|((n, p), pos)| ((*n, p.clone()), pos.distance(cur)))
                        .filter(|(_, d)| *d <= reach)
                        .min_by(|a, b| a.1.total_cmp(&b.1));
                    if let Some(((n, p), _)) = best {
                        rebind = Some((is_in, pidx, n, p));
                    }
                }
            }
            resp.on_hover_text("drag to re-bind this group port to another inner socket");
        }
        if let Some((is_in, pidx, node, port)) = rebind {
            if let Some(level) = self.edit_stack.last_mut() {
                let bnd = if is_in {
                    &mut level.orig_inputs
                } else {
                    &mut level.orig_outputs
                };
                if let Some(b) = bnd.get_mut(pidx) {
                    b.node = node;
                    b.port = port;
                }
            }
            // Only the boundary spec changed (not the body graph), so the interface boxes just
            // redraw against the new endpoint next frame; the parent composite's port + wires
            // follow this boundary when the body is written back on exit.
        }
    }

    /// Split a boundary port into its own new interface box, offset from the body (Blender's
    /// "duplicate the Group Input" — scatter a socket near where it's used).
    pub(crate) fn split_iface_port(&mut self, is_input: bool, port_idx: usize) {
        let Some(level) = self.edit_stack.last_mut() else {
            return;
        };
        let count = if is_input {
            level.orig_inputs.len()
        } else {
            level.orig_outputs.len()
        };
        let boxes = if is_input {
            &mut level.in_boxes
        } else {
            &mut level.out_boxes
        };
        // Preserve the invariant "every boundary index lives in exactly one box": if boxes were
        // never initialized (e.g. just restacked), seed one stacked box holding all ports first.
        if boxes.is_empty() {
            boxes.push(IfaceBox {
                pos: egui::pos2(0.0, 0.0),
                ports: (0..count).collect(),
            });
        }
        // remove it from whatever box holds it
        let mut pos = egui::pos2(0.0, 0.0);
        for bx in boxes.iter_mut() {
            if let Some(k) = bx.ports.iter().position(|&p| p == port_idx) {
                bx.ports.remove(k);
                pos = bx.pos + egui::vec2(0.0, 70.0);
            }
        }
        boxes.retain(|bx| !bx.ports.is_empty());
        boxes.push(IfaceBox {
            pos,
            ports: vec![port_idx],
        });
    }

    /// Reset the interface layout to a single in-box + out-box (re-stack).
    pub(crate) fn restack_iface(&mut self) {
        if let Some(level) = self.edit_stack.last_mut() {
            level.in_boxes.clear();
            level.out_boxes.clear();
        }
    }

    /// Keep interface-box port indices valid after a boundary is added/removed.
    fn iface_boxes_after_add(&mut self, is_input: bool, new_idx: usize) {
        if let Some(level) = self.edit_stack.last_mut() {
            let boxes = if is_input {
                &mut level.in_boxes
            } else {
                &mut level.out_boxes
            };
            if let Some(first) = boxes.first_mut() {
                first.ports.push(new_idx);
            }
        }
    }

    fn iface_boxes_after_remove(&mut self, is_input: bool, removed: usize) {
        if let Some(level) = self.edit_stack.last_mut() {
            let boxes = if is_input {
                &mut level.in_boxes
            } else {
                &mut level.out_boxes
            };
            for bx in boxes.iter_mut() {
                bx.ports.retain(|&p| p != removed);
                for p in bx.ports.iter_mut() {
                    if *p > removed {
                        *p -= 1;
                    }
                }
            }
            boxes.retain(|bx| !bx.ports.is_empty());
        }
    }

    /// Pop back to a given stack depth (breadcrumb click). `depth` is the number of levels that
    /// should remain on the stack afterward.
    pub(crate) fn pop_to(&mut self, depth: usize) {
        while self.edit_stack.len() > depth {
            self.pop_level();
        }
    }

    /// Clear transient interaction/display state when the document swaps.
    fn reset_nav_transient(&mut self) {
        self.selected = None;
        self.iface_selected = false;
        self.body_sel = None;
        self.body_param_edit = None;
        self.param_edit = None;
        self.drag_start = None;
        self.pending_wire = None;
        self.wire_grab = None;
        self.box_sel = None;
        self.cut_stroke.clear();
        self.add_menu_at = None;
        self.values.clear();
        self.history.clear();
        self.textures.clear();
        self.last_tick = None;
        self.tick_count = 0;
        self.run = crate::RunState::Stopped;
        self.accumulator = 0.0;
        self.tune_results.clear();
    }

    /// The interface editor for the body you're currently inside (Blender's Group Input/Output):
    /// rename / remove / add the loop or branch's boundary in & out ports. Edits the top edit
    /// level's boundary contract; renames are migrated onto the parent composite's wires on exit.
    pub(crate) fn body_interface_editor(&mut self, ui: &mut egui::Ui) {
        let Some(level) = self.edit_stack.last() else {
            return;
        };
        ui.heading("⇥ interface");
        ui.small(format!(
            "the in/out ports of `{}` — what flows into and out of this zone",
            level.template_name
        ));
        ui.small("⧉ splits a port into its own movable box · drag boxes on the canvas");
        ui.separator();

        // Inner ports available to expose as new boundaries (unconnected, not already a boundary).
        let mut avail_in: Vec<(usize, String)> = Vec::new();
        let mut avail_out: Vec<(usize, String)> = Vec::new();
        {
            let level = self.edit_stack.last().unwrap();
            for (id, node) in self.graph.nodes() {
                if node.node_type() == TOMBSTONE_TYPE {
                    continue;
                }
                for p in node.inputs() {
                    let exposed = level
                        .orig_inputs
                        .iter()
                        .any(|b| b.node == id.0 && b.port == p.name);
                    let fed = self
                        .graph
                        .edges()
                        .any(|e| e.to == id && e.to_port == p.name);
                    if !exposed && !fed {
                        avail_in.push((id.0, p.name.to_string()));
                    }
                }
                for p in node.outputs() {
                    let exposed = level
                        .orig_outputs
                        .iter()
                        .any(|b| b.node == id.0 && b.port == p.name);
                    if !exposed {
                        avail_out.push((id.0, p.name.to_string()));
                    }
                }
            }
        }

        enum IfaceEdit {
            Rename(bool, usize, String),
            Remove(bool, usize),
            Add(bool, usize, String),
            Split(bool, usize),
            Restack,
        }
        let mut edit: Option<IfaceEdit> = None;
        let level = self.edit_stack.last().unwrap();

        ui.label(egui::RichText::new("inputs").small().strong());
        for (i, b) in level.orig_inputs.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.small("⇥");
                let mut nm = b.name.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut nm).desired_width(120.0))
                    .changed()
                    && !nm.trim().is_empty()
                    && nm != b.name
                {
                    edit = Some(IfaceEdit::Rename(true, i, nm));
                }
                ui.weak(format!("#{}·{}", b.node, b.port));
                if ui
                    .small_button("⧉")
                    .on_hover_text("move to its own box")
                    .clicked()
                {
                    edit = Some(IfaceEdit::Split(true, i));
                }
                if level.orig_inputs.len() > 1 && ui.small_button("✕").clicked() {
                    edit = Some(IfaceEdit::Remove(true, i));
                }
            });
        }
        if !avail_in.is_empty() {
            ui.menu_button("➕ input", |ui| {
                for (node, port) in &avail_in {
                    if ui.button(format!("#{node} · {port}")).clicked() {
                        edit = Some(IfaceEdit::Add(true, *node, port.clone()));
                        ui.close_menu();
                    }
                }
            });
        }

        ui.label(egui::RichText::new("outputs").small().strong());
        for (i, b) in level.orig_outputs.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.small("⇥");
                let mut nm = b.name.clone();
                if ui
                    .add(egui::TextEdit::singleline(&mut nm).desired_width(120.0))
                    .changed()
                    && !nm.trim().is_empty()
                    && nm != b.name
                {
                    edit = Some(IfaceEdit::Rename(false, i, nm));
                }
                ui.weak(format!("#{}·{}", b.node, b.port));
                if ui
                    .small_button("⧉")
                    .on_hover_text("move to its own box")
                    .clicked()
                {
                    edit = Some(IfaceEdit::Split(false, i));
                }
                if level.orig_outputs.len() > 1 && ui.small_button("✕").clicked() {
                    edit = Some(IfaceEdit::Remove(false, i));
                }
            });
        }
        if !avail_out.is_empty() {
            ui.menu_button("➕ output", |ui| {
                for (node, port) in &avail_out {
                    if ui.button(format!("#{node} · {port}")).clicked() {
                        edit = Some(IfaceEdit::Add(false, *node, port.clone()));
                        ui.close_menu();
                    }
                }
            });
        }

        ui.separator();
        if ui
            .button("⤢ restack boxes")
            .on_hover_text("collapse the interface back to one input box + one output box")
            .clicked()
        {
            edit = Some(IfaceEdit::Restack);
        }

        // Apply to the level's boundary contract (written to the template + migrated on exit).
        // Boundary add/remove shifts port indices, so the interface boxes must be re-indexed
        // afterward (done outside the `level` borrow via the post-action).
        enum Post {
            Added(bool, usize),
            Removed(bool, usize),
            Split(bool, usize),
            Restack,
        }
        let mut post: Option<Post> = None;
        if let Some(e) = edit {
            // Split/Restack don't touch the boundary contract — defer to the post section.
            if let IfaceEdit::Split(is_in, i) = e {
                post = Some(Post::Split(is_in, i));
            } else if let IfaceEdit::Restack = e {
                post = Some(Post::Restack);
            } else {
                let level = self.edit_stack.last_mut().unwrap();
                match e {
                    IfaceEdit::Rename(is_in, i, new) => {
                        let list = if is_in {
                            &mut level.orig_inputs
                        } else {
                            &mut level.orig_outputs
                        };
                        if list.iter().all(|b| b.name != new) {
                            let old = std::mem::replace(&mut list[i].name, new.clone());
                            level.renames.push((is_in, old, new));
                        }
                    }
                    IfaceEdit::Remove(is_in, i) => {
                        let list = if is_in {
                            &mut level.orig_inputs
                        } else {
                            &mut level.orig_outputs
                        };
                        list.remove(i);
                        post = Some(Post::Removed(is_in, i));
                    }
                    IfaceEdit::Add(is_in, node, port) => {
                        let base = port.clone();
                        let name = {
                            let taken = |n: &str| {
                                level.orig_inputs.iter().any(|b| b.name == n)
                                    || level.orig_outputs.iter().any(|b| b.name == n)
                            };
                            if taken(&base) {
                                (2..)
                                    .map(|k| format!("{base}_{k}"))
                                    .find(|n| !taken(n))
                                    .unwrap()
                            } else {
                                base
                            }
                        };
                        let bs = BoundarySpec { name, node, port };
                        let idx = if is_in {
                            level.orig_inputs.push(bs);
                            level.orig_inputs.len() - 1
                        } else {
                            level.orig_outputs.push(bs);
                            level.orig_outputs.len() - 1
                        };
                        post = Some(Post::Added(is_in, idx));
                    }
                    IfaceEdit::Split(..) | IfaceEdit::Restack => unreachable!(),
                }
            }
        }
        match post {
            Some(Post::Added(is_in, idx)) => self.iface_boxes_after_add(is_in, idx),
            Some(Post::Removed(is_in, idx)) => self.iface_boxes_after_remove(is_in, idx),
            Some(Post::Split(is_in, i)) => self.split_iface_port(is_in, i),
            Some(Post::Restack) => self.restack_iface(),
            None => {}
        }
    }

    /// The breadcrumb bar (root ▸ group ▸ …). Clicking a segment climbs out to it.
    pub(crate) fn breadcrumb_ui(&mut self, ui: &mut egui::Ui) {
        if self.edit_stack.is_empty() {
            return;
        }
        let mut jump: Option<usize> = None;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if ui
                .selectable_label(false, "⌂ root")
                .on_hover_text("back to the top level")
                .clicked()
            {
                jump = Some(0);
            }
            let crumbs: Vec<String> = self.edit_stack.iter().map(|l| l.crumb.clone()).collect();
            for (i, c) in crumbs.iter().enumerate() {
                ui.weak("▸");
                let last = i + 1 == crumbs.len();
                if ui.selectable_label(last, c).clicked() {
                    jump = Some(i + 1);
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak("editing a group body — Tab or click a crumb to exit");
            });
        });
        if let Some(depth) = jump {
            self.pop_to(depth);
        }
    }
}

#[cfg(test)]
mod tests {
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
    fn out(app: &mut OctansApp, n: NodeId, port: &'static str) -> f64 {
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        *t.output(n, port).unwrap().downcast_ref::<f64>().unwrap()
    }

    /// Tab into the fib loop, edit a body node's config, Tab out → the loop recomputes with the
    /// edit, and the recursion restored the parent document. Mirrors the fullscreen edit but via
    /// the recursive view.
    #[test]
    fn enter_edit_exit_writes_body_back_and_restores_parent() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        assert_eq!(out(&mut app, fib, "s"), 5.0, "baseline fib s=5");
        let parent_nodes = app.graph.node_count();

        app.enter_composite(fib.0);
        assert_eq!(app.edit_stack.len(), 1, "entered one level");
        // inside: the body is a live graph of the fib template (3 math nodes)
        assert!(app.graph.node_count() >= 3);
        // change node 2's op from add to subtract (the s = t0+t1 adder → t0-t1)
        let node2 = NodeId(2);
        let cfg = serde_json::json!({ "op": "subtract" });
        let rebuilt = app.node_registry.build("octans.math.math", &cfg).unwrap();
        app.graph.replace_node(node2, rebuilt);
        app.recompile();

        app.pop_level();
        assert_eq!(app.edit_stack.len(), 0, "exited to root");
        assert_eq!(
            app.graph.node_count(),
            parent_nodes,
            "parent document restored"
        );
        // fib with s=a-b: (1,1)→(0,1)→(-1,0)→(-1,-1) ⇒ s=-1
        assert_eq!(
            out(&mut app, fib, "s"),
            -1.0,
            "body edit written back + loop rebuilt"
        );

        // and the write-back is one undoable step
        app.undo();
        assert_eq!(
            out(&mut app, fib, "s"),
            5.0,
            "undo restores the original body"
        );
    }

    /// Entering a group does not leak parent per-node state (colors/labels) into the child.
    #[test]
    fn entering_isolates_per_node_state() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        app.node_colors.insert(0, [1, 2, 3]);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        assert!(
            app.node_colors.is_empty(),
            "child starts with no color tags"
        );
        app.pop_level();
        assert_eq!(
            app.node_colors.get(&0),
            Some(&[1, 2, 3]),
            "parent colors restored"
        );
    }
}

#[cfg(test)]
mod iface_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use eframe::egui;
    use octans_core::NodeId;

    fn fib_loop(app: &OctansApp) -> NodeId {
        app.graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap()
    }

    /// Renaming a loop's input via the interface (inside the body) renames the loop node's port
    /// on exit AND migrates the parent wire feeding it (no orphan).
    #[test]
    fn interface_rename_inside_body_migrates_parent_wire() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        // wire a source into the loop's "a" input at the parent level
        let src = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        assert!(app.try_connect(src, "value", fib, "a"));

        app.enter_composite(fib.0);
        // rename boundary input "a" → "seed" via the level
        {
            let level = app.edit_stack.last_mut().unwrap();
            let i = level
                .orig_inputs
                .iter()
                .position(|b| b.name == "a")
                .unwrap();
            let old = std::mem::replace(&mut level.orig_inputs[i].name, "seed".into());
            level.renames.push((true, old, "seed".into()));
        }
        app.pop_level();

        assert!(
            app.graph
                .node(fib)
                .unwrap()
                .inputs()
                .iter()
                .any(|p| p.name == "seed"),
            "port renamed"
        );
        assert!(
            app.graph.has_edge(src, "value", fib, "seed"),
            "parent wire migrated to new port"
        );
        assert!(
            !app.graph.has_edge(src, "value", fib, "a"),
            "old-port wire gone"
        );
    }

    /// A no-op enter→exit must not push an undo entry or wipe the redo stack.
    #[test]
    fn noop_enter_exit_leaves_history_untouched() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        // create an undo entry then undo it, so redo is pending
        let n = app.add_node_from_catalog("octans.math.value").unwrap();
        let _ = n;
        app.undo();
        let undo_len = app.undo_stack.len();
        let redo_len = app.redo_stack.len();
        assert!(redo_len > 0, "redo pending after undo");

        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        app.pop_level(); // no edits inside
        assert_eq!(app.undo_stack.len(), undo_len, "no spurious undo entry");
        assert_eq!(app.redo_stack.len(), redo_len, "redo stack preserved");
    }

    /// Switching scenes while inside a group discards the recursion (no dangling stack).
    #[test]
    fn scene_switch_inside_group_clears_the_stack() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        assert_eq!(app.edit_stack.len(), 1);
        app.set_scene(SceneKind::Diagnostics);
        assert!(
            app.edit_stack.is_empty(),
            "scene switch abandoned the recursion"
        );
        assert!(!app.iface_selected);
    }

    /// Splitting a boundary port moves it out of the stacked box into its own box; restack
    /// collapses everything back to a single box.
    #[test]
    fn split_then_restack_iface_boxes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        // seed one input box holding all input boundaries
        let n_in = app.edit_stack.last().unwrap().orig_inputs.len();
        assert!(n_in >= 2, "fib loop exposes ≥2 inputs");
        {
            let level = app.edit_stack.last_mut().unwrap();
            level.in_boxes.push(crate::navigate::IfaceBox {
                pos: egui::pos2(0.0, 0.0),
                ports: (0..n_in).collect(),
            });
        }
        app.split_iface_port(true, 0);
        {
            let level = app.edit_stack.last().unwrap();
            assert_eq!(level.in_boxes.len(), 2, "split created a second box");
            assert!(
                level.in_boxes.iter().any(|b| b.ports == vec![0]),
                "port 0 is alone in its own box"
            );
            let stacked = level.in_boxes.iter().find(|b| b.ports.len() > 1);
            assert!(
                stacked.map(|b| !b.ports.contains(&0)).unwrap_or(true),
                "port 0 removed from the stacked box"
            );
        }
        app.restack_iface();
        assert!(
            app.edit_stack.last().unwrap().in_boxes.is_empty(),
            "restack cleared the boxes for lazy re-init"
        );

        // Splitting straight from the empty (restacked) state must not orphan the other ports:
        // it seeds a full stack first, then peels port 1 off.
        app.split_iface_port(true, 1);
        let level = app.edit_stack.last().unwrap();
        let all: std::collections::HashSet<usize> = level
            .in_boxes
            .iter()
            .flat_map(|b| b.ports.iter().copied())
            .collect();
        assert_eq!(
            all,
            (0..n_in).collect(),
            "every boundary still lives in some box after split-from-empty"
        );
        assert!(level.in_boxes.iter().any(|b| b.ports == vec![1]));
    }

    /// Removing a boundary re-indexes the interface boxes: the removed port drops out and every
    /// higher index shifts down by one (so boxes keep pointing at the right boundaries).
    #[test]
    fn removing_boundary_reindexes_boxes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        // Pure box-index math: a box holding boundary indices {0,2} and another holding {1}.
        {
            let level = app.edit_stack.last_mut().unwrap();
            level.in_boxes = vec![
                crate::navigate::IfaceBox {
                    pos: egui::pos2(0.0, 0.0),
                    ports: vec![0, 2],
                },
                crate::navigate::IfaceBox {
                    pos: egui::pos2(0.0, 0.0),
                    ports: vec![1],
                },
            ];
        }
        // remove boundary index 1: box2 empties (dropped), box1's `2` shifts to `1`
        app.iface_boxes_after_remove(true, 1);
        let level = app.edit_stack.last().unwrap();
        assert_eq!(level.in_boxes.len(), 1, "emptied box was pruned");
        assert_eq!(
            level.in_boxes[0].ports,
            vec![0, 1],
            "index 2 shifted down to 1"
        );
    }
}
