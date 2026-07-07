//! Composite CONTAINERS — the Blender-zone look for Loop/Map/Strategy/BranchSwitch nodes.
//!
//! A placed composite draws as a box you can see into: a category-colored header with the kind
//! icon, a tab strip (one tab per branch, ● marks the branch that ran last tick, `× count` on
//! loops), the node's ordinary pins, and the backing template's body graph rendered INSIDE the
//! box. Body nodes are clickable — selecting one opens its properties (editing the template,
//! rebuilding every composite that uses it). ▾/▸ collapses a container back to a plain node; ⛶
//! still opens the fullscreen view.

use crate::layout::Layout;
use crate::model::ViewGraph;
use crate::OctansApp;
use eframe::egui::{self, Rect};
use std::collections::HashMap;

/// Margin inside a container, world units.
pub(crate) const MARGIN: f32 = 10.0;
/// Tab-strip height, world units.
pub(crate) const TAB_H: f32 = 20.0;
/// The body render must fit this box (world units) — the scale shrinks to suit.
const MAX_BODY: (f32, f32) = (440.0, 320.0);

/// Everything the canvas needs to draw one expanded composite container.
pub(crate) struct ContainerDraw {
    pub kind: String,
    pub branches: Vec<String>,
    /// Per-branch display names (parallel to `branches`; falls back to the template name).
    pub labels: Vec<String>,
    /// Selected branch tab (clamped).
    pub tab: usize,
    /// Template of the selected tab, if it still exists.
    pub template: Option<String>,
    pub count: usize,
    /// World-space offset of the body region inside the node rect.
    pub body_off: egui::Vec2,
    /// Uniform scale from body-layout space to world space.
    pub scale: f32,
}

/// A cached, laid-out body view for one template, plus its Blender-style boundary boxes: an
/// input box on the left and an output box on the right that the zone's values flow through.
#[derive(Clone)]
pub(crate) struct BodyCache {
    pub view: ViewGraph,
    pub lay: Layout,
    /// Union of body nodes AND the two boundary boxes (drives the container size).
    pub bounds: Rect,
    /// `(boundary name, inner node idx, inner port)` — the template's declared inputs/outputs.
    pub inputs: Vec<(String, usize, String)>,
    pub outputs: Vec<(String, usize, String)>,
    /// The left ("… in") and right ("… out") boundary boxes, body-local space.
    pub in_box: Rect,
    pub out_box: Rect,
}

/// Boundary-box width, body-local units.
pub(crate) const BOUND_W: f32 = 96.0;
/// Gap between a boundary box and the body nodes, body-local units.
pub(crate) const BOUND_GAP: f32 = 46.0;

pub(crate) fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "loop" => "🔁",
        "sim" => "🌀",
        "map" => "∥",
        "strategy" => "⚖",
        "branch_switch" => "🔀",
        "bool_switch" => "🔘",
        "group" => "▣",
        _ => "◈",
    }
}

impl OctansApp {
    /// Ensure `body_cache` holds a laid-out view for `name`; returns whether one exists.
    pub(crate) fn ensure_body_cache(&mut self, name: &str) -> bool {
        if self.body_cache.contains_key(name) {
            return true;
        }
        let Some(spec) = self
            .templates
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, s)| s.clone())
        else {
            return false;
        };
        let view = self.body_view(&spec);
        if view.nodes.is_empty() {
            return false;
        }
        let lay = crate::layout::layout(&view);
        let mut nodes_bounds = lay.rects[0];
        for r in &lay.rects {
            nodes_bounds = nodes_bounds.union(*r);
        }
        // Blender-style boundary boxes: values enter through a box on the left and leave
        // through one on the right.
        let inputs: Vec<(String, usize, String)> = spec
            .inputs
            .iter()
            .map(|b| (b.name.clone(), b.node, b.port.clone()))
            .collect();
        let outputs: Vec<(String, usize, String)> = spec
            .outputs
            .iter()
            .map(|b| (b.name.clone(), b.node, b.port.clone()))
            .collect();
        let box_h = |rows: usize| {
            crate::layout::TITLE_H + rows.max(1) as f32 * crate::layout::PIN_ROW + 6.0
        };
        let cy = nodes_bounds.center().y;
        let in_box = Rect::from_min_size(
            egui::pos2(
                nodes_bounds.min.x - BOUND_GAP - BOUND_W,
                cy - box_h(inputs.len()) * 0.5,
            ),
            egui::vec2(BOUND_W, box_h(inputs.len())),
        );
        let out_box = Rect::from_min_size(
            egui::pos2(
                nodes_bounds.max.x + BOUND_GAP,
                cy - box_h(outputs.len()) * 0.5,
            ),
            egui::vec2(BOUND_W, box_h(outputs.len())),
        );
        let bounds = nodes_bounds.union(in_box).union(out_box);
        self.body_cache.insert(
            name.to_string(),
            BodyCache {
                view,
                lay,
                bounds,
                inputs,
                outputs,
                in_box,
                out_box,
            },
        );
        true
    }

    /// Refresh the per-composite draw info + return the size overrides for the layout pass.
    /// Collapsed composites (and ones whose template vanished) stay plain nodes.
    pub(crate) fn refresh_containers(&mut self) -> HashMap<usize, (f32, f32)> {
        let infos: Vec<(usize, crate::CompositeInfo)> = self
            .composite_branches
            .iter()
            .map(|(id, i)| (*id, i.clone()))
            .collect();
        self.containers.clear();
        let mut sizes = HashMap::new();
        for (id, info) in infos {
            if self.collapsed.contains(&id) || info.branches.is_empty() {
                continue;
            }
            let alive = self
                .graph
                .node(octans_core::NodeId(id))
                .map(|n| n.node_type() != octans_core::TOMBSTONE_TYPE)
                .unwrap_or(false);
            if !alive {
                continue;
            }
            let tab = self
                .branch_tab_of
                .get(&id)
                .copied()
                .unwrap_or(0)
                .min(info.branches.len() - 1);
            let name = info.branches[tab].clone();
            let cached = self.ensure_body_cache(&name);
            let (body_w, body_h, scale) = match self.body_cache.get(&name) {
                Some(c) if cached => {
                    let (bw, bh) = (c.bounds.width().max(1.0), c.bounds.height().max(1.0));
                    let s = (MAX_BODY.0 / bw).min(MAX_BODY.1 / bh).min(0.7);
                    (bw * s, bh * s, s)
                }
                _ => (160.0, 40.0, 1.0), // missing template: room for the error note
            };
            let pins = self
                .graph
                .node(octans_core::NodeId(id))
                .map(|n| n.inputs().len().max(n.outputs().len()).max(1))
                .unwrap_or(1) as f32;
            let pins_h = pins * crate::layout::PIN_ROW;
            let header_h = crate::layout::TITLE_H + TAB_H;
            let w = (body_w + 2.0 * MARGIN).max(crate::layout::NODE_W);
            let h = header_h + pins_h + body_h + 2.0 * MARGIN;
            sizes.insert(id, (w, h));
            self.containers.insert(
                id,
                ContainerDraw {
                    kind: info.kind.clone(),
                    labels: (0..info.branches.len())
                        .map(|i| {
                            // Explicit label wins; else show the template name only for real
                            // Groups — a private zone body's auto-name (`·zone7`) shows as blank
                            // (the tab falls back to its selector value like `0` / `true`).
                            let explicit = info.labels.get(i).filter(|s| !s.is_empty());
                            match explicit {
                                Some(s) => s.clone(),
                                None if self.private_bodies.contains(&info.branches[i]) => {
                                    String::new()
                                }
                                None => info.branches[i].clone(),
                            }
                        })
                        .collect(),
                    branches: info.branches.clone(),
                    tab,
                    template: cached.then_some(name),
                    count: info.count,
                    body_off: egui::vec2(MARGIN, header_h + pins_h + MARGIN * 0.5),
                    scale,
                },
            );
        }
        sizes
    }
}
