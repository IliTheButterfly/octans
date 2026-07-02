//! Zones & the fullscreen composite view — Blender-geometry-nodes-style editing for composite
//! nodes (Map / Loop / Strategy / BranchSwitch).
//!
//! A placed composite is a **box you can open**: ⛶ (or double-click) shows it fullscreen with a
//! TAB per case branch. From there, **⇩ unfold** inlines the branch's nodes into the main canvas
//! inside its labeled frame — the frame is the *zone*. Edit the zone with every normal tool
//! (add, wire, params, sockets), then **♻ sync** re-captures the frame's members into the
//! template and rebuilds every composite that uses it. That's the geometry-nodes loop/simulation
//! workflow: bodies live in the main view, composites consume them.

use crate::OctansApp;
use eframe::egui::{self, Color32};
use octans_core::NodeId;

impl OctansApp {
    /// Which branch of a composite is *live* right now (for the tab indicator): a BranchSwitch's
    /// effective `select`, or a Strategy's handle selection.
    pub(crate) fn live_branch(&self, id: usize) -> Option<usize> {
        let info = self.composite_branches.get(&id)?;
        match info.kind.as_str() {
            "branch_switch" => {
                // wired select → read the feeder's latest value; unwired → the socket/default
                if let Some(e) = self
                    .graph
                    .edges()
                    .find(|e| e.to.0 == id && e.to_port == "select")
                {
                    self.values
                        .get(&(e.from.0, e.from_port))
                        .and_then(|v| v.downcast_ref::<u32>())
                        .map(|s| *s as usize)
                } else {
                    Some(
                        self.graph
                            .input_default(NodeId(id), "select")
                            .and_then(|v| v.downcast_ref::<u32>())
                            .map(|s| *s as usize)
                            .unwrap_or(0),
                    )
                }
            }
            "strategy" => self
                .strategies
                .iter()
                .find(|(n, _)| n.0 == id)
                .map(|(_, h)| h.selected()),
            _ => None,
        }
        .map(|s| s.min(info.branches.len().saturating_sub(1)))
    }

    /// The fullscreen composite view: tabs per branch, a large body render, unfold-as-zone.
    pub(crate) fn expanded_window(&mut self, ctx: &egui::Context) {
        let Some(id) = self.expanded else {
            return;
        };
        let Some(info) = self.composite_branches.get(&id).cloned() else {
            self.expanded = None;
            return;
        };
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.expanded = None;
            return;
        }
        let node_label = self
            .graph
            .node(NodeId(id))
            .map(|n| n.node_type().rsplit('.').next().unwrap_or("?").to_string())
            .unwrap_or_else(|| "?".into());
        let live = self.live_branch(id);

        let screen = ctx.screen_rect().shrink(28.0);
        let mut open = true;
        let mut unfold: Option<String> = None;
        egui::Window::new(format!("⛶ {node_label} #{id}"))
            .open(&mut open)
            .collapsible(false)
            .fixed_rect(screen)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (i, name) in info.branches.iter().enumerate() {
                        let is_live = live == Some(i);
                        let label = if is_live {
                            format!("● {name}")
                        } else {
                            name.clone()
                        };
                        let resp = ui.selectable_label(self.branch_tab == i, label);
                        if is_live {
                            resp.clone().on_hover_text("this branch ran last tick");
                        }
                        if resp.clicked() {
                            self.branch_tab = i;
                        }
                    }
                    if info.kind == "loop" {
                        ui.weak(format!("× {}", info.count));
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.weak("Esc closes");
                        let tab = self.branch_tab.min(info.branches.len().saturating_sub(1));
                        if ui
                            .button("⇩ unfold into canvas")
                            .on_hover_text(
                                "inline this branch's nodes into the main view (its frame is \
                                 the zone) — edit them there, then ♻ sync the zone",
                            )
                            .clicked()
                        {
                            unfold = Some(info.branches[tab].clone());
                        }
                    });
                });
                ui.separator();
                let tab = self.branch_tab.min(info.branches.len().saturating_sub(1));
                match self
                    .templates
                    .iter()
                    .find(|(n, _)| *n == info.branches[tab])
                    .cloned()
                {
                    Some((_, spec)) => {
                        let h = ui.available_height() - 24.0;
                        self.body_preview(ui, &spec, h.max(120.0));
                    }
                    None => {
                        ui.colored_label(
                            Color32::from_rgb(230, 170, 70),
                            "template no longer exists",
                        );
                    }
                }
            });
        if let Some(name) = unfold {
            if let Some(idx) = self.templates.iter().position(|(n, _)| *n == name) {
                self.instantiate_template(idx);
                self.expanded = None;
            }
        }
        if !open {
            self.expanded = None;
        }
    }

    /// Re-capture a zone (frame) into its template and rebuild every composite using it — the
    /// "♻ sync" that closes the geometry-nodes editing loop. Not yet undoable (noted in help).
    pub fn sync_zone(&mut self, frame_idx: usize) {
        let Some((name, members)) = self.group_frames.get(frame_idx).cloned() else {
            return;
        };
        let live: Vec<usize> = members
            .iter()
            .copied()
            .filter(|&m| {
                self.graph
                    .node(NodeId(m))
                    .map(|n| n.node_type() != octans_core::TOMBSTONE_TYPE)
                    .unwrap_or(false)
            })
            .collect();
        if live.is_empty() {
            self.edit_error = Some("zone has no live members".into());
            return;
        }
        let Some(mut spec) = self.selection_spec(&live) else {
            return; // selection_spec sets edit_error
        };
        // Preserve the template's existing boundary contract wherever the endpoint still exists:
        // keep old names (so the composite's ports don't get renamed, orphaning its graph
        // edges), and re-add old boundaries the fresh capture can't discover — e.g. an output
        // that's also consumed inside the body, or an input that's now socketed. Only endpoints
        // whose node slot still holds the same node type are trusted.
        if let Some((_, old)) = self.templates.iter().find(|(n, _)| *n == name) {
            let same_node = |i: usize| {
                old.nodes.get(i).map(|n| &n.type_id) == spec.nodes.get(i).map(|n| &n.type_id)
            };
            let missing_ins: Vec<_> = old
                .inputs
                .iter()
                .filter(|ob| {
                    same_node(ob.node)
                        && !spec
                            .edges
                            .iter()
                            .any(|e| e.to == ob.node && e.to_port == ob.port)
                        && !spec
                            .inputs
                            .iter()
                            .any(|b| b.node == ob.node && b.port == ob.port)
                })
                .cloned()
                .collect();
            let missing_outs: Vec<_> = old
                .outputs
                .iter()
                .filter(|ob| {
                    same_node(ob.node)
                        && !spec
                            .outputs
                            .iter()
                            .any(|b| b.node == ob.node && b.port == ob.port)
                })
                .cloned()
                .collect();
            spec.inputs.extend(missing_ins);
            spec.outputs.extend(missing_outs);
            for (fresh, olds) in [
                (&mut spec.inputs, &old.inputs),
                (&mut spec.outputs, &old.outputs),
            ] {
                for b in fresh.iter_mut() {
                    if let Some(ob) = olds.iter().find(|o| o.node == b.node && o.port == b.port) {
                        b.name = ob.name.clone();
                    }
                }
            }
        }
        match octans_core::GroupTemplate::from_spec(
            &name,
            spec.clone(),
            self.node_registry.clone(),
            self.graph.registry(),
        ) {
            Ok(_) => {
                if let Some(slot) = self.templates.iter_mut().find(|(n, _)| *n == name) {
                    slot.1 = spec;
                } else {
                    self.templates.push((name.clone(), spec));
                }
                self.rebuild_composites_using(&name);
                self.io_status = Some(format!("zone `{name}` synced"));
                self.edit_error = None;
            }
            Err(e) => self.edit_error = Some(format!("zone sync failed: {e:?}")),
        }
    }

    /// Rebuild every composite whose branches include `template` (after a zone sync). Boundary
    /// changes can orphan edges — that surfaces as a compile error to fix by rewiring.
    pub(crate) fn rebuild_composites_using(&mut self, template: &str) {
        let affected: Vec<(usize, crate::CompositeInfo)> = self
            .composite_branches
            .iter()
            .filter(|(_, info)| info.branches.iter().any(|b| b == template))
            .map(|(id, info)| (*id, info.clone()))
            .collect();
        for (id, info) in affected {
            let rebuilt: Option<Box<dyn octans_core::Node>> = match info.kind.as_str() {
                "strategy" => {
                    if let Some((node, handle)) =
                        self.build_strategy(&info.branches[0], &info.branches[1])
                    {
                        self.strategies.retain(|(n, _)| n.0 != id);
                        self.strategies.push((NodeId(id), handle));
                        Some(node)
                    } else {
                        None
                    }
                }
                "branch_switch" => self.build_branch_switch(&info.branches[0], &info.branches[1]),
                kind => self.build_composite(kind, &info.branches[0], info.count),
            };
            match rebuilt {
                Some(node) => self.graph.replace_node(NodeId(id), node),
                None => {
                    self.edit_error = Some(format!(
                        "couldn't rebuild composite #{id} from `{template}`"
                    ))
                }
            }
        }
        self.rebuild_after_edit();
    }

    /// Add the current selection to a zone's membership (nodes you placed inside the frame).
    pub fn zone_add_selected(&mut self, frame_idx: usize) {
        let sel: Vec<usize> = self.sel_set.iter().copied().collect();
        if let Some((_, members)) = self.group_frames.get_mut(frame_idx) {
            for s in sel {
                if !members.contains(&s) {
                    members.push(s);
                }
            }
        }
    }

    /// Remove the current selection from a zone's membership.
    pub fn zone_remove_selected(&mut self, frame_idx: usize) {
        if let Some((_, members)) = self.group_frames.get_mut(frame_idx) {
            members.retain(|m| !self.sel_set.contains(m));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::{NodeId, Value};

    fn out_f64(tick: &octans_core::Tick, node: NodeId, port: &'static str) -> Option<f64> {
        tick.output(node, port)
            .and_then(|v| v.downcast_ref::<f64>().copied())
    }

    /// The geometry-nodes round trip: the loops scene's `fib` zone (an inlined group frame) gets
    /// a socket edit on one member, ♻ sync re-captures it — carrying the socket as a body
    /// default — and the Loop composite that consumes the template is rebuilt and computes the
    /// new recurrence. Boundary names survive, so the loop's existing wires stay valid.
    #[test]
    fn zone_sync_recaptures_socket_edits_and_rebuilds_the_loop() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib_loop = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap();

        // baseline: 3 iterations of (a,b) → (a+b, a) from (1,1) → s = 5
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);
        assert_eq!(out_f64(&t, fib_loop, "s"), Some(5.0));

        // type 1.0 into the spare `b` socket of the zone's first member (the `t = a` adder):
        // the recurrence becomes (a,b) → (a+b+1, a+1)
        let (name, members) = app.group_frames[0].clone();
        assert_eq!(name, "fib");
        app.graph
            .set_input_default(NodeId(members[0]), "b", Value::new(1.0f64))
            .unwrap();
        app.sync_zone(0);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);

        // the socket traveled into the template as a body default…
        let (_, spec) = app.templates.iter().find(|(n, _)| n == "fib").unwrap();
        assert_eq!(spec.defaults.len(), 1);
        assert_eq!(
            (spec.defaults[0].node, spec.defaults[0].port.as_str()),
            (0, "b")
        );
        // …and boundary names were preserved, so the loop's wires stayed valid
        assert!(spec.inputs.iter().any(|b| b.name == "a"));
        assert!(spec.outputs.iter().any(|b| b.name == "s"));

        // the rebuilt loop runs the new recurrence: (1,1) → (3,2) → (6,4) → (11,7)
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);
        assert_eq!(out_f64(&t, fib_loop, "s"), Some(11.0));
    }
}
