//! Properties-panel sections for editor-managed constructs: composites (Loop/Map/Strategy/
//! BranchSwitch) and feedback (z⁻¹) pairs. These aren't config-backed serde nodes — their
//! "parameters" live in the editor's `CompositeInfo` / the graph's feedback records — but they
//! get the same Blender-grade treatment: loop count spinner, backing-template swap, an
//! add/remove/reorder branch list, and feedback element-type + initial-value editors. Every
//! change is undoable (`CompositeEdit` / `FeedbackEdit`).

use crate::history::{EdgeRec, EditAction};
use crate::{CompositeInfo, OctansApp};
use eframe::egui::{self, Color32};
use octans_core::{NodeId, TypeSpec, Value};

impl OctansApp {
    /// Rebuild composite `id` to match `info` (kind stays, branches/count may differ), pruning
    /// edges that no longer fit. Returns the pruned edges, or `None` when the build failed (the
    /// graph is untouched then).
    pub(crate) fn rebuild_composite_node(
        &mut self,
        id: usize,
        info: &CompositeInfo,
    ) -> Option<Vec<EdgeRec>> {
        let rebuilt: Option<Box<dyn octans_core::Node>> = match info.kind.as_str() {
            "strategy" => {
                if let Some((node, handle)) = self.build_strategy_n(&info.branches) {
                    self.strategies.retain(|(n, _)| n.0 != id);
                    self.strategies.push((NodeId(id), handle));
                    Some(node)
                } else {
                    None
                }
            }
            "branch_switch" => self.build_branch_switch_n(&info.branches),
            kind => self.build_composite(kind, info.branches.first()?, info.count),
        };
        let node = rebuilt?;
        self.graph.replace_node(NodeId(id), node);
        let dropped = self
            .graph
            .prune_orphan_edges(NodeId(id))
            .into_iter()
            .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
            .collect();
        self.composite_branches.insert(id, info.clone());
        Some(dropped)
    }

    /// Apply an edited `CompositeInfo` to a placed composite, undoably.
    pub(crate) fn apply_composite_edit(&mut self, id: usize, after: CompositeInfo) {
        let Some(before) = self.composite_branches.get(&id).cloned() else {
            return;
        };
        match self.rebuild_composite_node(id, &after) {
            Some(dropped) => {
                self.push_edit(EditAction::CompositeEdit {
                    id,
                    before,
                    after,
                    dropped_edges: dropped,
                });
                self.edit_error = None;
                self.rebuild_after_edit();
            }
            None => {
                self.edit_error = Some(
                    "composite rebuild failed — branches must share one boundary signature".into(),
                );
            }
        }
    }

    /// The composite section of the properties panel: kind, loop count, backing template(s) with
    /// add/remove/reorder, fullscreen/collapse.
    pub(crate) fn composite_properties_section(&mut self, ui: &mut egui::Ui, sel: NodeId) {
        let Some(info) = self.composite_branches.get(&sel.0).cloned() else {
            return;
        };
        let names: Vec<String> = self.templates.iter().map(|(n, _)| n.clone()).collect();
        ui.horizontal(|ui| {
            ui.strong(format!(
                "{} {}",
                crate::containers::kind_icon(&info.kind),
                info.kind.replace('_', " ")
            ));
            if ui.button("⛶").on_hover_text("open fullscreen").clicked() {
                self.expanded = Some(sel.0);
                self.branch_tab = 0;
            }
            let is_collapsed = self.collapsed.contains(&sel.0);
            if ui
                .button(if is_collapsed { "▸" } else { "▾" })
                .on_hover_text("collapse/expand the container on the canvas")
                .clicked()
            {
                if !self.collapsed.remove(&sel.0) {
                    self.collapsed.insert(sel.0);
                }
                self.relayout();
            }
        });

        let mut after: Option<CompositeInfo> = None;
        // Loop count — Blender's repeat-zone iteration count.
        if info.kind == "loop" {
            let mut count = info.count.max(1);
            ui.horizontal(|ui| {
                ui.label("iterations");
                if ui
                    .add(egui::DragValue::new(&mut count).range(1..=1024))
                    .changed()
                {
                    let mut a = info.clone();
                    a.count = count;
                    after = Some(a);
                }
            });
        }

        // Branch list: swap any row's template; N-ary composites also add/remove/reorder.
        let n_ary = matches!(info.kind.as_str(), "strategy" | "branch_switch");
        ui.label(egui::RichText::new("branches").small().strong());
        let live = self.live_branch(sel.0);
        for (i, b) in info.branches.iter().enumerate() {
            ui.horizontal(|ui| {
                if live == Some(i) {
                    ui.colored_label(Color32::from_rgb(140, 200, 140), "●")
                        .on_hover_text("ran last tick");
                }
                let mut pick = b.clone();
                egui::ComboBox::from_id_salt(("branch-pick", sel.0, i))
                    .selected_text(pick.clone())
                    .show_ui(ui, |ui| {
                        for name in &names {
                            if ui.selectable_label(pick == *name, name).clicked() {
                                pick = name.clone();
                            }
                        }
                    });
                if pick != *b {
                    let mut a = info.clone();
                    a.branches[i] = pick;
                    after = Some(a);
                }
                if n_ary {
                    if info.branches.len() > 1 && ui.small_button("✕").clicked() {
                        let mut a = info.clone();
                        a.branches.remove(i);
                        after = Some(a);
                    }
                    if i > 0 && ui.small_button("⬆").clicked() {
                        let mut a = info.clone();
                        a.branches.swap(i - 1, i);
                        after = Some(a);
                    }
                }
            });
        }
        if n_ary {
            ui.horizontal(|ui| {
                if ui
                    .small_button("➕ add branch")
                    .on_hover_text("append another case (same boundary signature)")
                    .clicked()
                {
                    if let Some(first) = info.branches.first() {
                        let mut a = info.clone();
                        a.branches.push(first.clone());
                        after = Some(a);
                    }
                }
            });
        }
        if let Some(a) = after {
            self.apply_composite_edit(sel.0, a);
        }
        ui.separator();
    }

    /// The feedback (z⁻¹) section: element type + initial value, applied by rebuilding the pair
    /// in place (same node slots, edges reconnected where they still fit).
    pub(crate) fn feedback_properties_section(&mut self, ui: &mut egui::Ui, sel: NodeId) {
        let Some((reader, writer, ty, initial)) = self
            .graph
            .feedback_details(sel)
            .map(|(r, w, t, i)| (r, w, t.clone(), i.clone()))
        else {
            return;
        };
        ui.strong("z⁻¹ feedback");
        ui.small("the reader emits what the writer received last tick");
        let elem_before = ty.id.to_string();
        let initial_json = self
            .graph
            .registry()
            .serializer(ty.id)
            .and_then(|s| s(&initial));

        let mut new_elem: Option<String> = None;
        ui.horizontal(|ui| {
            ui.label("element");
            let types = self.type_list();
            egui::ComboBox::from_id_salt(("fb-elem", sel.0))
                .selected_text(elem_before.rsplit('.').next().unwrap_or("?").to_string())
                .show_ui(ui, |ui| {
                    for (id, disp) in &types {
                        if ui.selectable_label(elem_before == *id, disp).clicked()
                            && elem_before != *id
                        {
                            new_elem = Some(id.clone());
                        }
                    }
                });
        });
        let mut new_initial: Option<serde_json::Value> = None;
        if let Some(mut j) = initial_json.clone() {
            ui.horizontal(|ui| {
                ui.label("initial");
                if crate::params::json_editor(ui, &mut j) {
                    new_initial = Some(j);
                }
            });
        } else {
            ui.weak("initial value not editable (type has no serializer)");
        }

        if new_elem.is_some() || new_initial.is_some() {
            let elem_after = new_elem.unwrap_or_else(|| elem_before.clone());
            let initial_after = match (&new_initial, &initial_json) {
                (Some(j), _) => Some(j.clone()),
                (None, Some(j)) if elem_after == elem_before => Some(j.clone()),
                _ => None,
            };
            self.apply_feedback_edit(reader, writer, &elem_after, initial_after);
        }
        ui.separator();
    }

    /// Swap a feedback pair's element type / initial value in place (same node slots), pruning
    /// edges the new type invalidates. Undoable.
    pub(crate) fn apply_feedback_edit(
        &mut self,
        reader: NodeId,
        writer: NodeId,
        elem_after: &str,
        initial_after_json: Option<serde_json::Value>,
    ) {
        let Some((_, _, ty, initial)) = self.graph.feedback_details(reader) else {
            return;
        };
        let (elem_before, initial_before) = (ty.id.to_string(), initial.clone());
        let initial_before_json = self
            .graph
            .registry()
            .serializer(ty.id)
            .and_then(|s| s(&initial_before));

        let Some((elem_static, initial_val)) =
            self.feedback_value(elem_after, initial_after_json.as_ref())
        else {
            self.edit_error = Some(format!(
                "`{elem_after}` can't back a feedback (no JSON round-trip for the initial value)"
            ));
            return;
        };
        let dropped = self.swap_feedback(reader, writer, elem_static, initial_val);
        let after_json = initial_after_json.unwrap_or(serde_json::Value::Null);
        self.push_edit(EditAction::FeedbackEdit {
            reader: reader.0,
            writer: writer.0,
            elem_before,
            elem_after: elem_after.to_string(),
            initial_before: initial_before_json.unwrap_or(serde_json::Value::Null),
            initial_after: after_json,
            dropped_edges: dropped,
        });
        self.edit_error = None;
        self.rebuild_after_edit();
    }

    /// Resolve an element id + optional initial JSON into a leaked type id and a typed `Value`
    /// (probing 0.0 / 0 / false when no JSON is given).
    pub(crate) fn feedback_value(
        &self,
        elem: &str,
        initial: Option<&serde_json::Value>,
    ) -> Option<(&'static str, Value)> {
        let elem_static: &'static str = Box::leak(elem.to_string().into_boxed_str());
        let de = self.graph.registry().deserializer(elem_static)?;
        let val = match initial {
            Some(j) => de(j),
            None => [
                serde_json::json!(0.0),
                serde_json::json!(0),
                serde_json::json!(false),
            ]
            .iter()
            .find_map(de),
        }?;
        Some((elem_static, val))
    }

    /// Tear down + restore a feedback pair IN ITS SLOTS with a new type/initial, reconnecting
    /// the edges that still type-check; returns the ones that didn't.
    pub(crate) fn swap_feedback(
        &mut self,
        reader: NodeId,
        writer: NodeId,
        elem: &'static str,
        initial: Value,
    ) -> Vec<EdgeRec> {
        let edges: Vec<EdgeRec> = self
            .graph
            .edges()
            .filter(|e| e.from == reader || e.to == reader || e.from == writer || e.to == writer)
            .map(|e| {
                (
                    e.from.0,
                    e.from_port.to_string(),
                    e.to.0,
                    e.to_port.to_string(),
                )
            })
            .collect();
        self.graph.remove_feedback(reader);
        self.graph
            .restore_feedback(reader, writer, TypeSpec::scalar(elem), initial);
        let mut dropped = Vec::new();
        for (f, fp, t, tp) in edges {
            if self.graph.connect(NodeId(f), &fp, NodeId(t), &tp).is_err() {
                dropped.push((f, fp, t, tp));
            }
        }
        dropped
    }
}

#[cfg(test)]
mod ux_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::{NodeId, ParamKind, Value};

    fn out_f64(tick: &octans_core::Tick, node: NodeId, port: &'static str) -> Option<f64> {
        tick.output(node, port)
            .and_then(|v| v.downcast_ref::<f64>().copied())
    }

    fn fib_loop(app: &OctansApp) -> NodeId {
        app.graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap()
    }

    /// Demo scenes arrive with their composites drawn as CONTAINERS (boxes with the body inside),
    /// wider than a plain node and carrying draw info for the canvas.
    #[test]
    fn composites_render_as_containers_out_of_the_box() {
        let app = OctansApp::from_scene(SceneKind::Loops);
        assert_eq!(app.containers.len(), 2, "both loops get containers");
        let fib = fib_loop(&app);
        let cd = app.containers.get(&fib.0).expect("fib container");
        assert_eq!(cd.kind, "loop");
        assert_eq!(cd.count, 3);
        assert!(cd.template.is_some(), "body cached");
        assert!(
            app.layout.rects[fib.0].width() > crate::layout::NODE_W,
            "container claims room for its body"
        );
        // Collapsing shrinks it back to a plain node.
        let mut app = app;
        app.collapsed.insert(fib.0);
        app.relayout();
        assert!(!app.containers.contains_key(&fib.0));
        assert!((app.layout.rects[fib.0].width() - crate::layout::NODE_W).abs() < 0.5);
    }

    /// The loop-count property rebuilds the composite (undoably): 4 fib iterations from (1,1)
    /// give s = 8 instead of 5.
    #[test]
    fn loop_count_edit_is_applied_and_undoable() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        let mut after = app.composite_branches.get(&fib.0).cloned().unwrap();
        after.count = 4;
        app.apply_composite_edit(fib.0, after);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);

        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(8.0));

        app.undo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(5.0));
        app.redo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(8.0));
    }

    /// A BranchSwitch grows to N branches from the properties panel (same-signature guard holds)
    /// and the whole edit round-trips through undo.
    #[test]
    fn branch_switch_gains_a_third_branch() {
        let mut app = OctansApp::from_scene(SceneKind::Branches);
        let (sw, info) = app
            .composite_branches
            .iter()
            .map(|(id, i)| (*id, i.clone()))
            .next()
            .unwrap();
        let mut after = info.clone();
        after.branches.push("invert_t".into());
        app.apply_composite_edit(sw, after);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        assert_eq!(app.composite_branches[&sw].branches.len(), 3);
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);

        app.undo();
        assert_eq!(app.composite_branches[&sw].branches.len(), 2);
    }

    /// Editing a node INSIDE a composite container (via the template) changes what the composite
    /// computes; undo restores both template and behavior. This is the container→template→rebuild
    /// path the body_node_properties panel drives.
    #[test]
    fn template_edit_rebuilds_composites_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        // fib body node 0 is the `t = a + b(socket 0)` adder; make it a subtract instead:
        // recurrence (a,b) → (a+b, a-0) is unchanged for t… so instead retune node 2 (s adder)
        // into a subtract: s = t0 - t1 → (1,1)→(0,1),( -1,0)… simpler: bump node0's config op to
        // "multiply": t' = a*0 = 0 → wait node0 has socket-free b default 0. Keep it decisive:
        // change node 2 (a+b) to "subtract": iter from (1,1): s=a-b.
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.clone())
            .unwrap();
        let mut edited = spec.clone();
        edited.nodes[2].config = serde_json::json!({ "op": "subtract" });
        assert!(app.set_template_undoable("fib", edited, false));

        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        // (a,b) → (a-b, a): (1,1)→(0,1)→(-1,0)→(-1,-1) ⇒ s = -1
        assert_eq!(out_f64(&t, fib, "s"), Some(-1.0));

        app.undo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(5.0));
        app.redo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(-1.0));
    }

    /// ♻ zone sync is now one undoable step.
    #[test]
    fn zone_sync_is_undoable() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        let members = app.group_frames[0].1.clone();
        app.graph
            .set_input_default(NodeId(members[0]), "b", Value::new(1.0f64))
            .unwrap();
        app.sync_zone(0);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(11.0));

        app.undo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, fib, "s"), Some(5.0), "sync undone in one step");
    }

    /// The feedback pair's initial value is editable in place: the counter starts from the new
    /// value, the pair keeps its node slots and wires, and undo restores the old start.
    #[test]
    fn feedback_initial_edit_applies_in_place_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let (reader, writer, _) = app.graph.feedbacks().next().unwrap();
        app.apply_feedback_edit(reader, writer, "octans.f64", Some(serde_json::json!(10.0)));
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);

        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, reader, "value"), Some(10.0));
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, reader, "value"), Some(11.0));

        app.undo();
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(out_f64(&t, reader, "value"), Some(0.0));
    }

    /// LogFmt's args are data: adding one through the config (what the List property editor
    /// produces) rebuilds the node with a new typed input port.
    #[test]
    fn logfmt_args_list_edit_adds_a_port() {
        let app = OctansApp::from_scene(SceneKind::Diagnostics);
        let (id, cfg) = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.diag.log_fmt")
            .map(|(id, n)| (id, n.to_json()))
            .unwrap();
        assert_eq!(app.graph.node(id).unwrap().inputs().len(), 1);
        // schema declares the dynamic list (what the panel renders as add/remove rows)
        let schema = app.graph.node(id).unwrap().param_schema().unwrap();
        let args = schema.fields.iter().find(|f| f.name == "args").unwrap();
        assert!(matches!(args.kind, ParamKind::List { .. }));

        let mut edited = cfg.clone();
        edited["args"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({ "name": "extra", "elem": "octans.f64" }));
        let rebuilt = app
            .node_registry
            .build("octans.diag.log_fmt", &edited)
            .unwrap();
        let ins = rebuilt.inputs();
        assert_eq!(ins.len(), 2);
        assert!(ins
            .iter()
            .any(|p| p.name == "extra" && p.ty.id == "octans.f64"));
    }

    /// Shrinking a Gather's arity drops the edge into the vanished port — and records it so undo
    /// brings the wire back.
    #[test]
    fn arity_shrink_prunes_and_undo_restores_the_wire() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let g3 = app
            .add_node_with_config(
                "octans.core.gather",
                serde_json::json!({ "elem": "octans.f64", "arity": 3 }),
            )
            .unwrap();
        let a = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        assert!(app.try_connect(a, "value", g3, "in2"));
        let before = app.graph.node(g3).unwrap().to_json();

        // What the properties panel does on `arity: 3 → 2`:
        let after = serde_json::json!({ "elem": "octans.f64", "arity": 2 });
        let node = app
            .node_registry
            .build("octans.core.gather", &after)
            .unwrap();
        app.graph.replace_node(g3, node);
        let dropped: Vec<crate::history::EdgeRec> = app
            .graph
            .prune_orphan_edges(g3)
            .into_iter()
            .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
            .collect();
        assert_eq!(dropped.len(), 1, "the in2 wire fell off");
        app.push_edit(crate::history::EditAction::ParamEdit {
            id: g3.0,
            type_id: "octans.core.gather".into(),
            before,
            after,
            dropped_edges: dropped,
        });

        app.undo();
        assert!(
            app.graph
                .edges()
                .any(|e| e.to == g3 && e.to_port == "in2" && e.from == a),
            "undo restored the pruned wire"
        );
    }

    /// set_scene keeps the scene's own templates/composites/frames (regression: they were
    /// cleared right after being assigned).
    #[test]
    fn set_scene_keeps_editor_metadata() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.set_scene(SceneKind::Loops);
        assert_eq!(app.templates.len(), 2);
        assert_eq!(app.composite_branches.len(), 2);
        assert_eq!(app.group_frames.len(), 1);
        assert_eq!(
            app.containers.len(),
            2,
            "containers refresh on scene switch"
        );
    }

    /// Undoing a template instantiation also removes its zone frame (and redo restores it).
    #[test]
    fn instantiation_frame_undoes_with_the_nodes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let frames_before = app.group_frames.len();
        app.instantiate_template(0);
        assert_eq!(app.group_frames.len(), frames_before + 1);
        app.undo();
        assert_eq!(app.group_frames.len(), frames_before);
        app.redo();
        assert_eq!(app.group_frames.len(), frames_before + 1);
    }
}

#[cfg(test)]
mod container_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;

    /// Branch switches get the SAME container treatment as loops: tabs per branch in the header
    /// draw info, and Blender-style boundary boxes flank the body.
    #[test]
    fn branch_switch_containers_have_tabs_and_boundary_boxes() {
        let app = OctansApp::from_scene(SceneKind::Branches);
        let (id, cd) = app.containers.iter().next().expect("switch container");
        assert_eq!(cd.kind, "branch_switch");
        assert_eq!(cd.branches, vec!["invert_t", "blur_t"], "one tab per case");
        assert_eq!(app.composite_branches[id].kind, "branch_switch");

        let bc = app.body_cache.get("invert_t").expect("body cached");
        assert_eq!(bc.inputs.len(), 1, "image flows in through the left box");
        assert_eq!(bc.outputs.len(), 1, "and out through the right box");
        assert!(bc.in_box.right() < bc.lay.rects[0].left());
        assert!(bc.out_box.left() > bc.lay.rects[0].right());
        assert!(bc.bounds.contains_rect(bc.in_box) && bc.bounds.contains_rect(bc.out_box));
    }

    /// The Math node exposes exactly the operands its op uses (Blender behavior): `floor` is
    /// unary, `add` binary, `multiply_add` ternary — and changing the op reshapes the ports.
    #[test]
    fn math_sockets_follow_the_op() {
        let app = OctansApp::from_scene(SceneKind::Diagnostics);
        let port_names = |op: &str| -> Vec<&'static str> {
            app.node_registry
                .build("octans.math.math", &serde_json::json!({ "op": op }))
                .unwrap()
                .inputs()
                .iter()
                .map(|p| p.name)
                .collect()
        };
        assert_eq!(port_names("floor"), vec!["a"]);
        assert_eq!(port_names("add"), vec!["a", "b"]);
        assert_eq!(port_names("multiply_add"), vec!["a", "b", "c"]);
        assert_eq!(port_names("wrap"), vec!["a", "b", "c"]);
    }
}

#[cfg(test)]
mod nary_regression {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::{NodeId, Value};

    /// Regression (review finding): syncing a template used by a switch with ≠2 branches must
    /// neither panic (1 branch) nor silently truncate (3 branches).
    #[test]
    fn template_sync_preserves_n_ary_branch_lists() {
        let mut app = OctansApp::from_scene(SceneKind::Branches);
        let (sw, info) = app
            .composite_branches
            .iter()
            .map(|(id, i)| (*id, i.clone()))
            .next()
            .unwrap();
        // grow to 3 branches, then edit the shared template → rebuild must keep all 3
        let mut three = info.clone();
        three.branches.push("invert_t".into());
        app.apply_composite_edit(sw, three);
        assert_eq!(app.composite_branches[&sw].branches.len(), 3);
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "invert_t")
            .map(|(_, s)| s.clone())
            .unwrap();
        assert!(app.set_template_undoable("invert_t", spec.clone(), false));
        assert_eq!(
            app.composite_branches[&sw].branches.len(),
            3,
            "rebuild kept all branches"
        );
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);

        // shrink to ONE branch, then sync again → previously indexed branches[1] and panicked
        let mut one = app.composite_branches[&sw].clone();
        one.branches = vec!["blur_t".into()];
        app.apply_composite_edit(sw, one);
        assert_eq!(app.composite_branches[&sw].branches.len(), 1);
        let bspec = app
            .templates
            .iter()
            .find(|(n, _)| n == "blur_t")
            .map(|(_, s)| s.clone())
            .unwrap();
        assert!(app.set_template_undoable("blur_t", bspec, false));
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        // engine still ticks: select clamps to the single branch
        let (r, w) = (app.graph.node_count(), ());
        let _ = (r, w);
        let t = app.engine.as_mut().expect("compiles").run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);
        // and the socketed select can exceed the branch count safely
        let _ = app
            .graph
            .set_input_default(NodeId(sw), "select", Value::new(7u32));
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert!(t.ok(), "select clamps: {:?}", t.faults);
    }
}
