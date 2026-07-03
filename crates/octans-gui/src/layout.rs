//! Pure layered layout: assign each node a rectangle in world space, left→right by depth level.
//! No window/egui-context needed (`Rect`/`Pos2` are plain math), so this is unit-tested in CI.

use crate::model::{ViewGraph, ViewNode};
use eframe::egui::{pos2, vec2, Rect};

pub const NODE_W: f32 = 180.0;
pub const TITLE_H: f32 = 22.0;
pub const PIN_ROW: f32 = 18.0;
pub const PAD: f32 = 10.0;
pub const COL_GAP: f32 = 120.0;
pub const ROW_GAP: f32 = 28.0;

/// World-space rectangles + the depth level per node, index-aligned with `ViewGraph::nodes`.
#[derive(Clone)]
pub struct Layout {
    pub rects: Vec<Rect>,
    /// Depth level (the parallel "wave" the scheduler runs the node in); same value drives x.
    pub levels: Vec<usize>,
}

/// Box height: a title row plus one row per pin (whichever side has more), plus padding.
pub fn node_height(n: &ViewNode) -> f32 {
    let rows = n.inputs.len().max(n.outputs.len()).max(1) as f32;
    TITLE_H + rows * PIN_ROW + PAD
}

/// Longest-path depth level per node — exactly the scheduler's notion: a node's level is
/// `1 + max(predecessor levels)`, so all nodes at one level are mutually independent and run
/// concurrently. Relaxed over all edges (graphs are small).
pub fn node_levels(view: &ViewGraph) -> Vec<usize> {
    let n = view.nodes.len();
    let mut level = vec![0usize; n];
    for _ in 0..n {
        for e in &view.edges {
            let cand = level[e.from.0] + 1;
            if cand > level[e.to.0] {
                level[e.to.0] = cand;
            }
        }
    }
    level
}

/// Lay nodes out left→right, one column per depth level.
pub fn layout(view: &ViewGraph) -> Layout {
    layout_with(view, &std::collections::HashMap::new())
}

/// Like [`layout`], but nodes listed in `sizes` (keyed by `NodeId.0`) get an explicit box size —
/// how composite CONTAINERS claim room for the body drawn inside them. Every column advances by
/// its widest box.
pub fn layout_with(
    view: &ViewGraph,
    sizes: &std::collections::HashMap<usize, (f32, f32)>,
) -> Layout {
    let n = view.nodes.len();
    let levels = node_levels(view);
    let max_level = levels.iter().copied().max().unwrap_or(0);

    // Group nodes by level (column), then run a Sugiyama-style barycenter ordering so a node sits
    // near the average height of its neighbours in the adjacent column. Chains straighten out and
    // wires stop cutting diagonally across unrelated nodes.
    let mut by_level: Vec<Vec<usize>> = vec![Vec::new(); max_level + 1];
    for i in 0..n {
        by_level[levels[i]].push(i);
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut succs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in &view.edges {
        if e.from.0 != e.to.0 {
            preds[e.to.0].push(e.from.0);
            succs[e.from.0].push(e.to.0);
        }
    }
    let mut pos_in: Vec<f32> = vec![0.0; n];
    for lvl in &by_level {
        for (k, &i) in lvl.iter().enumerate() {
            pos_in[i] = k as f32;
        }
    }
    for iter in 0..6 {
        // Alternate sweep direction: even = order by predecessors, odd = by successors.
        let forward = iter % 2 == 0;
        let order: Vec<usize> = if forward {
            (1..=max_level).collect()
        } else {
            (0..max_level).rev().collect()
        };
        for l in order {
            let neigh = if forward { &preds } else { &succs };
            let mut scored: Vec<(f32, usize)> = by_level[l]
                .iter()
                .map(|&i| {
                    let ns = &neigh[i];
                    let bc = if ns.is_empty() {
                        pos_in[i]
                    } else {
                        ns.iter().map(|&p| pos_in[p]).sum::<f32>() / ns.len() as f32
                    };
                    (bc, i)
                })
                .collect();
            // Stable sort keeps ties in their current order (avoids needless shuffling).
            scored.sort_by(|a, b| a.0.total_cmp(&b.0));
            by_level[l] = scored.into_iter().map(|(_, i)| i).collect();
            for (k, &i) in by_level[l].iter().enumerate() {
                pos_in[i] = k as f32;
            }
        }
    }

    let mut rects = vec![Rect::ZERO; n];
    let mut col_x = 0.0f32;
    for col in &by_level {
        let mut y = 0.0f32;
        let mut col_w = NODE_W;
        for &i in col {
            // An explicit size override is authoritative for HEIGHT (so a collapsed node can
            // shrink below its natural pin-row height); width is at least NODE_W.
            let (w, h) = match sizes.get(&i) {
                Some(&(w, h)) => (w.max(NODE_W), h),
                None => (NODE_W, node_height(&view.nodes[i])),
            };
            rects[i] = Rect::from_min_size(pos2(col_x, y), vec2(w, h));
            y += h + ROW_GAP;
            col_w = col_w.max(w);
        }
        col_x += col_w + COL_GAP;
    }
    Layout { rects, levels }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::SceneKind;

    #[test]
    fn diagnostics_lays_out_left_to_right_by_level() {
        let graph = SceneKind::Diagnostics.build().graph;
        let view = ViewGraph::from_graph(&graph);
        let lay = layout(&view);

        assert_eq!(lay.rects.len(), graph.node_count());
        // cam(0) → threshold(1) → blobcount(2) → probe(3) → {log(4), logfmt(5)}
        let x = |i: usize| lay.rects[i].left();
        assert!(x(0) < x(1), "camera left of threshold");
        assert!(x(1) < x(2), "threshold left of blobcount");
        assert!(x(2) < x(3), "blobcount left of probe");
        assert!(x(3) < x(4), "probe left of log");
        // log and logfmt are both fed by the probe → same column.
        assert_eq!(x(4), x(5), "the two sinks share a column");
    }
}
