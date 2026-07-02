//! Mini, read-only rendering of a [`BodySpec`] — how you *see inside* a group template, a Map/
//! Loop body, or a BranchSwitch branch without instantiating it. Nodes are rebuilt through the
//! serde factories just to introspect their ports, laid out with the normal layered layout, and
//! painted scaled-to-fit.

use crate::model::{PortInfo, ViewEdge, ViewGraph, ViewNode};
use crate::OctansApp;
use eframe::egui::{self, Color32, Stroke};
use octans_core::{BodySpec, NodeId};

impl OctansApp {
    /// Build a throwaway view model for a body spec (unknown node types are skipped).
    pub(crate) fn body_view(&self, spec: &BodySpec) -> ViewGraph {
        let nodes = spec
            .nodes
            .iter()
            .enumerate()
            .map(|(i, ns)| {
                let built = self.node_registry.build(&ns.type_id, &ns.config);
                let (label, inputs, outputs) = match &built {
                    Some(n) => (
                        n.node_type().to_string(),
                        n.inputs()
                            .iter()
                            .map(|p| PortInfo {
                                name: p.name.to_string(),
                                ty: crate::model::type_label(&p.ty),
                                ty_id: p.ty.id,
                                optional: p.optional,
                            })
                            .collect(),
                        n.outputs()
                            .iter()
                            .map(|p| PortInfo {
                                name: p.name.to_string(),
                                ty: crate::model::type_label(&p.ty),
                                ty_id: p.ty.id,
                                optional: p.optional,
                            })
                            .collect(),
                    ),
                    None => (ns.type_id.clone(), Vec::new(), Vec::new()),
                };
                ViewNode {
                    id: NodeId(i),
                    label,
                    inputs,
                    outputs,
                    dead: false,
                }
            })
            .collect();
        let edges = spec
            .edges
            .iter()
            .map(|e| ViewEdge {
                from: NodeId(e.from),
                from_port: e.from_port.clone(),
                to: NodeId(e.to),
                to_port: e.to_port.clone(),
            })
            .collect();
        ViewGraph { nodes, edges }
    }

    /// Paint a body spec scaled into an allocated preview strip.
    pub(crate) fn body_preview(&self, ui: &mut egui::Ui, spec: &BodySpec, height: f32) {
        let view = self.body_view(spec);
        if view.nodes.is_empty() {
            ui.weak("(empty)");
            return;
        }
        let lay = crate::layout::layout(&view);
        let mut bounds = lay.rects[0];
        for r in &lay.rects {
            bounds = bounds.union(*r);
        }

        let width = ui.available_width().max(120.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, egui::CornerRadius::same(3), Color32::from_gray(24));

        let scale = ((rect.width() - 16.0) / bounds.width().max(1.0))
            .min((rect.height() - 16.0) / bounds.height().max(1.0))
            .min(1.0);
        let to_screen = |p: egui::Pos2| -> egui::Pos2 {
            rect.min + egui::vec2(8.0, 8.0) + (p - bounds.min) * scale
        };

        // edges as straight lines between box centers-ish (right edge → left edge)
        for e in &view.edges {
            let a = lay.rects[e.from.0];
            let b = lay.rects[e.to.0];
            painter.line_segment(
                [to_screen(a.right_center()), to_screen(b.left_center())],
                Stroke::new(1.0, Color32::from_gray(130)),
            );
        }
        let font = egui::FontId::monospace((10.0 * scale.max(0.55)).max(6.0));
        for vn in &view.nodes {
            let r = egui::Rect::from_min_max(
                to_screen(lay.rects[vn.id.0].min),
                to_screen(lay.rects[vn.id.0].max),
            );
            painter.rect_filled(
                r,
                egui::CornerRadius::same(3),
                Color32::from_rgb(46, 52, 64),
            );
            painter.rect_stroke(
                r,
                egui::CornerRadius::same(3),
                Stroke::new(1.0, Color32::from_gray(90)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                r.min + egui::vec2(4.0, 2.0),
                egui::Align2::LEFT_TOP,
                vn.label.rsplit('.').next().unwrap_or(&vn.label),
                font.clone(),
                Color32::from_gray(220),
            );
        }

        // boundary summary under the strip
        let ins: Vec<&str> = spec.inputs.iter().map(|b| b.name.as_str()).collect();
        let outs: Vec<&str> = spec.outputs.iter().map(|b| b.name.as_str()).collect();
        ui.weak(format!("‹ {}   › {}", ins.join(", "), outs.join(", ")));
    }
}
