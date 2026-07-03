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

/// One saved editing level (the parent document while you edit a child body).
pub(crate) struct EditLevel {
    /// The template this level's child body writes back into.
    pub(crate) template_name: String,
    /// The child template's original boundary contract, preserved across the edit.
    pub(crate) orig_inputs: Vec<BoundarySpec>,
    pub(crate) orig_outputs: Vec<BoundarySpec>,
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

        // Write the edited body back (validates + rebuilds composites + records a TemplateEdit).
        if self.templates.iter().any(|(n, _)| *n == name) {
            self.set_template_undoable(&name, spec, false);
        } else {
            self.templates.push((name, spec));
        }
        self.rebuild_after_edit();
    }

    /// The boundary contract of the body currently being edited (its loop/group in & out ports),
    /// or `None` at the top level. The canvas draws these as interface markers on the ports.
    pub(crate) fn current_boundaries(&self) -> Option<(Vec<BoundarySpec>, Vec<BoundarySpec>)> {
        self.edit_stack
            .last()
            .map(|l| (l.orig_inputs.clone(), l.orig_outputs.clone()))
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
        self.body_sel = None;
        self.body_param_edit = None;
        self.param_edit = None;
        self.drag_start = None;
        self.pending_wire = None;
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
