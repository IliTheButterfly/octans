//! Group templates in the editor — Blender-style structural editing.
//!
//! Shift-click nodes to build a selection, **capture** it as a data-defined template
//! ([`BodySpec`]): internal edges stay inside, edges crossing the selection boundary (plus
//! unconnected required inputs) become the template's boundary ports. Templates then instantiate
//! from the palette — inlined as a group, fanned out under **Map** (data-parallel), or iterated
//! under **Loop** (a for/repeat zone). Templates persist in the save file.

use crate::history::{EdgeRec, EditAction};
use crate::OctansApp;
use eframe::egui;
use octans_core::{
    BodySpec, BoundarySpec, EdgeSpec, GroupTemplate, Loop, Map, Node, NodeId, NodeSpec,
};

impl OctansApp {
    /// Build a BodySpec from an explicit member list: internal edges stay inside; crossing
    /// edges, unconnected required inputs, and unconsumed outputs become boundary ports.
    /// `None` (with `edit_error` set) if a member's type has no serde factory.
    pub(crate) fn selection_spec(&mut self, sel_in: &[usize]) -> Option<BodySpec> {
        let mut sel: Vec<usize> = sel_in.to_vec();
        sel.sort_unstable();
        sel.dedup();
        let local: std::collections::HashMap<usize, usize> =
            sel.iter().enumerate().map(|(l, &g)| (g, l)).collect();

        let mut nodes = Vec::new();
        for &gid in &sel {
            let n = self.graph.node(NodeId(gid))?;
            nodes.push(NodeSpec {
                type_id: n.node_type().to_string(),
                config: n.to_json(),
            });
        }

        let all_edges: Vec<_> = self.graph.edges().collect();
        let mut edges = Vec::new();
        let mut inputs: Vec<BoundarySpec> = Vec::new();
        let mut outputs: Vec<BoundarySpec> = Vec::new();
        for e in &all_edges {
            match (local.get(&e.from.0), local.get(&e.to.0)) {
                (Some(&lf), Some(&lt)) => edges.push(EdgeSpec {
                    from: lf,
                    from_port: e.from_port.to_string(),
                    to: lt,
                    to_port: e.to_port.to_string(),
                }),
                (None, Some(&lt))
                    if !inputs.iter().any(|b| b.node == lt && b.port == e.to_port) =>
                {
                    inputs.push(BoundarySpec {
                        name: format!("{}_{lt}", e.to_port),
                        node: lt,
                        port: e.to_port.to_string(),
                    });
                }
                (Some(&lf), None)
                    if !outputs
                        .iter()
                        .any(|b| b.node == lf && b.port == e.from_port) =>
                {
                    outputs.push(BoundarySpec {
                        name: format!("{}_{lf}", e.from_port),
                        node: lf,
                        port: e.from_port.to_string(),
                    });
                }
                _ => {}
            }
        }
        let mut defaults = Vec::new();
        for &gid in &sel {
            let l = local[&gid];
            let n = self.graph.node(NodeId(gid))?;
            for p in n.inputs() {
                let fed = all_edges
                    .iter()
                    .any(|e| e.to.0 == gid && e.to_port == p.name);
                let listed = inputs.iter().any(|b| b.node == l && b.port == p.name);
                // A socketed (typed-into) value travels with the body instead of widening its
                // boundary — it stays editable by re-capturing after a socket change.
                if !fed && !listed {
                    if let Some(value) = self.socket_json(NodeId(gid), p.name) {
                        defaults.push(octans_core::DefaultSpec {
                            node: l,
                            port: p.name.to_string(),
                            value,
                        });
                        continue;
                    }
                }
                let socketed = self.graph.input_default(NodeId(gid), p.name).is_some();
                if !fed && !listed && !socketed && p.default.is_none() && !p.optional {
                    inputs.push(BoundarySpec {
                        name: format!("{}_{l}", p.name),
                        node: l,
                        port: p.name.to_string(),
                    });
                }
            }
            for p in n.outputs() {
                let consumed = all_edges
                    .iter()
                    .any(|e| e.from.0 == gid && e.from_port == p.name);
                let listed = outputs.iter().any(|b| b.node == l && b.port == p.name);
                if !consumed && !listed {
                    outputs.push(BoundarySpec {
                        name: format!("{}_{l}", p.name),
                        node: l,
                        port: p.name.to_string(),
                    });
                }
            }
        }

        Some(BodySpec {
            nodes,
            edges,
            inputs,
            outputs,
            defaults,
            portals: Vec::new(),
        })
    }

    /// Capture the current selection as a new named template. Fails (with a toolbar message)
    /// when a selected node's type has no serde factory — templates are data all the way down.
    pub fn capture_selection(&mut self) {
        let sel: Vec<usize> = self.sel_set.iter().copied().collect();
        if sel.is_empty() {
            self.edit_error = Some("nothing selected — shift-click nodes first".into());
            return;
        }
        let Some(spec) = self.selection_spec(&sel) else {
            self.edit_error = Some("selection includes a node that can't be templated".into());
            return;
        };
        self.template_counter += 1;
        let name = format!("group{}", self.template_counter);
        match GroupTemplate::from_spec(
            &name,
            spec.clone(),
            self.node_registry.clone(),
            self.graph.registry(),
        ) {
            Ok(_) => {
                self.templates.push((name.clone(), spec));
                self.edit_error = None;
                self.io_status = Some(format!("captured {} nodes as `{name}`", sel.len()));
            }
            Err(e) => self.edit_error = Some(format!("can't template: {e:?}")),
        }
    }

    /// Inline an instance of template `idx` into the graph (recorded as one undoable edit).
    pub fn instantiate_template(&mut self, idx: usize) {
        let Some((name, spec)) = self.templates.get(idx).cloned() else {
            return;
        };
        let facs = self.lowering_factories();
        let tpl = match GroupTemplate::from_spec(&name, spec, facs, self.graph.registry()) {
            Ok(t) => t,
            Err(e) => {
                self.edit_error = Some(format!("{e:?}"));
                return;
            }
        };
        let nodes_before = self.graph.node_count();
        let edges_before = self.graph.edges().count();
        match self.graph.add_group(&tpl) {
            Ok(_inst) => {
                let nodes: Vec<(usize, String, serde_json::Value)> = (nodes_before
                    ..self.graph.node_count())
                    .filter_map(|i| {
                        self.graph
                            .node(NodeId(i))
                            .map(|n| (i, n.node_type().to_string(), n.to_json()))
                    })
                    .collect();
                let edges: Vec<EdgeRec> = self
                    .graph
                    .edges()
                    .skip(edges_before)
                    .map(|e| {
                        (
                            e.from.0,
                            e.from_port.to_string(),
                            e.to.0,
                            e.to_port.to_string(),
                        )
                    })
                    .collect();
                let members: Vec<usize> = nodes.iter().map(|(i, _, _)| *i).collect();
                self.group_frames.push((name.clone(), members.clone()));
                self.push_edit(EditAction::AddMany {
                    nodes,
                    edges,
                    frame: Some((name.clone(), members)),
                });
                self.rebuild_after_edit();
            }
            Err(e) => self.edit_error = Some(format!("{e:?}")),
        }
    }

    /// Ungroup (Ctrl+Alt+G): inline a selected GROUP composite's body into the parent graph,
    /// migrating the composite's external wires onto the body's boundary endpoints, then delete
    /// the composite — the inverse of Ctrl+G. One `Compound` undo. Loops/switches/strategies
    /// aren't inlinable this way (feedback / multiple branches), so they're refused.
    pub(crate) fn ungroup_selected(&mut self) {
        let Some(sel) = self.selected else { return };
        let Some(info) = self.composite_branches.get(&sel.0).cloned() else {
            self.edit_error = Some("select a group to ungroup".into());
            return;
        };
        if info.kind != "group" {
            self.edit_error = Some("only groups can be ungrouped".into());
            return;
        }
        let name = info.branches.first().cloned().unwrap_or_default();
        let Some(spec) = self
            .templates
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.clone())
        else {
            return;
        };
        let facs = self.lowering_factories();
        let tpl = match GroupTemplate::from_spec(&name, spec, facs, self.graph.registry()) {
            Ok(t) => t,
            Err(e) => {
                self.edit_error = Some(format!("can't ungroup: {e:?}"));
                return;
            }
        };
        // Capture the composite's external wires (they'll move to the inlined body's boundary).
        let incoming: Vec<(NodeId, String, String)> = self
            .graph
            .edges()
            .filter(|e| e.to == sel)
            .map(|e| (e.from, e.from_port.to_string(), e.to_port.to_string()))
            .collect();
        let outgoing: Vec<(String, NodeId, String)> = self
            .graph
            .edges()
            .filter(|e| e.from == sel)
            .map(|e| (e.from_port.to_string(), e.to, e.to_port.to_string()))
            .collect();
        let pos = self
            .manual_pos
            .get(&sel.0)
            .copied()
            .unwrap_or_else(|| egui::pos2(60.0, 60.0));
        let nodes_before = self.graph.node_count();
        let edges_before = self.graph.edges().count();
        self.batched(|app| {
            let inst = match app.graph.add_group(&tpl) {
                Ok(i) => i,
                Err(e) => {
                    app.edit_error = Some(format!("can't ungroup: {e:?}"));
                    return;
                }
            };
            // Record the inlined nodes + their internal edges (undo tombstones them).
            let new_ids: Vec<usize> = (nodes_before..app.graph.node_count()).collect();
            let inodes: Vec<(usize, String, serde_json::Value)> = new_ids
                .iter()
                .filter_map(|&i| {
                    app.graph
                        .node(NodeId(i))
                        .map(|n| (i, n.node_type().to_string(), n.to_json()))
                })
                .collect();
            let iedges: Vec<EdgeRec> = app
                .graph
                .edges()
                .skip(edges_before)
                .map(|e| {
                    (
                        e.from.0,
                        e.from_port.to_string(),
                        e.to.0,
                        e.to_port.to_string(),
                    )
                })
                .collect();
            app.push_edit(EditAction::AddMany {
                nodes: inodes,
                edges: iedges,
                frame: None,
            });
            // Spread the inlined nodes around the old composite's spot.
            for (k, &i) in new_ids.iter().enumerate() {
                app.manual_pos.insert(
                    i,
                    pos + egui::vec2((k % 3) as f32 * 190.0, (k / 3) as f32 * 90.0),
                );
            }
            // Migrate the external wires onto the body's boundary endpoints.
            for (src, sp, comp_in) in &incoming {
                let (inode, iport) = inst.input(comp_in);
                app.try_connect(*src, sp, inode, iport);
            }
            for (comp_out, dst, dp) in &outgoing {
                let (onode, oport) = inst.output(comp_out);
                app.try_connect(onode, oport, *dst, dp);
            }
            app.delete_node(sel);
        });
        self.selected = None;
        self.sel_set.clear();
        self.relayout();
    }

    /// Build a Map/Loop node over a named template (used by placement and by redo).
    /// A `NodeRegistry` that can also rebuild composite nodes from a save file: the standard
    /// factories plus loop/map/strategy/branch_switch factories closing over the file's
    /// templates (their configs carry `branches` + `count`, baked in by `save_graph`). A factory
    /// with bad data panics — `load_graph` runs the build under `catch_unwind`.
    /// A template name that doesn't collide with an existing one (Blender's `.001` suffix style),
    /// treating `keep` (the name being renamed) as free. Empty input becomes `body`.
    fn unique_template_name(&self, want: &str, keep: &str) -> String {
        let want = want.trim();
        let want = if want.is_empty() { "body" } else { want };
        let taken = |s: &str| s != keep && self.templates.iter().any(|(n, _)| n == s);
        if !taken(want) {
            return want.to_string();
        }
        (1..)
            .map(|i| format!("{want}.{i:03}"))
            .find(|c| !taken(c))
            .unwrap()
    }

    /// Rename case `i` of a composite GLOBALLY (its tab label is the body's real name — a body is
    /// used once in its own context). No-op if unchanged; the new name is uniquified. Undoable.
    pub(crate) fn rename_case(&mut self, cid: usize, i: usize, new_name: &str) {
        let Some(old) = self
            .composite_branches
            .get(&cid)
            .and_then(|info| info.branches.get(i).cloned())
        else {
            return;
        };
        let new = self.unique_template_name(new_name, &old);
        if new == old {
            return;
        }
        self.push_edit(crate::history::EditAction::RenameTemplate {
            old: old.clone(),
            new: new.clone(),
        });
        self.rename_template_global(&old, &new);
    }

    /// Move a template name `from`→`to` everywhere it's referenced: the `templates` entry, the
    /// `private_bodies` set, every `composite_branches` branch (+ its tab label, so display stays
    /// in sync), and every nested `{branches:[…]}` baked into other templates' body specs — then
    /// rebuild the composites now referencing `to`. The rename is its own inverse (swap args).
    pub(crate) fn rename_template_global(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        for (n, spec) in self.templates.iter_mut() {
            if n == from {
                *n = to.to_string();
            }
            // Nested composites bake the branch name into their node config.
            for node in spec.nodes.iter_mut() {
                if let Some(arr) = node
                    .config
                    .get_mut("branches")
                    .and_then(|v| v.as_array_mut())
                {
                    for b in arr.iter_mut() {
                        if b.as_str() == Some(from) {
                            *b = serde_json::Value::String(to.to_string());
                        }
                    }
                }
            }
        }
        if self.private_bodies.remove(from) {
            self.private_bodies.insert(to.to_string());
        }
        for info in self.composite_branches.values_mut() {
            for (i, b) in info.branches.iter_mut().enumerate() {
                if b == from {
                    *b = to.to_string();
                    if info.labels.len() <= i {
                        info.labels.resize(i + 1, String::new());
                    }
                    info.labels[i] = to.to_string();
                }
            }
        }
        self.rebuild_composites_using(to);
    }

    /// The node factories used to LOWER a template body to a live graph — the plain serde factories
    /// PLUS composite factories over the current template set, so a body containing a composite
    /// (nested loop/group/switch/strategy) builds. Rebuilt from the live templates each call.
    pub(crate) fn lowering_factories(&self) -> std::sync::Arc<octans_core::NodeRegistry> {
        std::sync::Arc::new(Self::composite_factories(
            &self.templates,
            self.node_registry.clone(),
        ))
    }

    pub(crate) fn composite_factories(
        templates: &[(String, octans_core::BodySpec)],
        base: std::sync::Arc<octans_core::NodeRegistry>,
    ) -> octans_core::NodeRegistry {
        use std::sync::Arc;

        fn fresh_registry() -> octans_core::Registry {
            let mut r = octans_core::Registry::new();
            octans_core::register_primitives(&mut r);
            octans_nodes::register_node_types(&mut r);
            octans_nodes::register_tracking_types(&mut r);
            r
        }
        fn tpl(
            tpls: &[(String, octans_core::BodySpec)],
            name: &str,
            base: &Arc<octans_core::NodeRegistry>,
        ) -> GroupTemplate {
            let (n, s) = tpls
                .iter()
                .find(|(t, _)| t == name)
                .unwrap_or_else(|| panic!("composite references missing template `{name}`"));
            // Lower a branch template through a composite-AWARE registry (not the plain `base`), so
            // a body may itself contain composites — nested loops/groups recurse to any depth.
            let facs = Arc::new(crate::OctansApp::composite_factories(tpls, base.clone()));
            GroupTemplate::from_spec(n, s.clone(), facs, &fresh_registry())
                .unwrap_or_else(|e| panic!("template `{name}` no longer lowers: {e:?}"))
        }
        fn cfg_branches(cfg: &serde_json::Value) -> Vec<String> {
            serde_json::from_value(cfg.get("branches").cloned().unwrap_or_default())
                .ok()
                .filter(|b: &Vec<String>| !b.is_empty())
                .expect("composite config carries its branch templates")
        }
        fn leak(s: &str) -> &'static str {
            Box::leak(s.to_string().into_boxed_str())
        }

        let mut facs = octans_core::NodeRegistry::new();
        octans_nodes::register_std_factories(&mut facs);
        let tpls: Arc<Vec<(String, octans_core::BodySpec)>> = Arc::new(templates.to_vec());

        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.loop", move |cfg| {
            let names = cfg_branches(cfg);
            let count = cfg.get("count").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
            Box::new(Loop::group(count.max(1), &tpl(&t, &names[0], &b)))
        });
        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.map", move |cfg| {
            let names = cfg_branches(cfg);
            Box::new(Map::group(&tpl(&t, &names[0], &b)))
        });
        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.sim", move |cfg| {
            let names = cfg_branches(cfg);
            Box::new(octans_core::SimZone::group(&tpl(&t, &names[0], &b)))
        });
        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.strategy", move |cfg| {
            let names = cfg_branches(cfg);
            let mut builder = octans_core::Strategy::builder();
            for name in &names {
                builder = builder.group(leak(name), &tpl(&t, name, &b));
            }
            Box::new(builder.build())
        });
        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.group", move |cfg| {
            let names = cfg_branches(cfg);
            Box::new(octans_core::GroupNode::group(&tpl(&t, &names[0], &b)))
        });
        let (t, b) = (tpls.clone(), base.clone());
        facs.register("octans.core.branch_switch", move |cfg| {
            let names = cfg_branches(cfg);
            let mut builder = octans_core::BranchSwitch::builder();
            for name in &names {
                builder = builder.group(leak(name), &tpl(&t, name, &b));
            }
            Box::new(builder.build())
        });
        let (t, b) = (tpls, base);
        facs.register("octans.core.bool_switch", move |cfg| {
            let names = cfg_branches(cfg);
            let mut builder = octans_core::BoolSwitch::builder();
            for name in &names {
                builder = builder.group(leak(name), &tpl(&t, name, &b));
            }
            Box::new(builder.build())
        });
        facs
    }

    /// Rewrite a body so its interface is carried by first-class **Group Input / Group Output**
    /// nodes (Blender's model): appends a `group_input` node whose ports are the body's inputs and
    /// a `group_output` node whose ports are its outputs, wires the old boundary endpoints through
    /// them, and re-points the boundaries at the new nodes. Idempotent (a body that already has
    /// them is returned unchanged). This is what lets you wire/disconnect a zone's I/O as ordinary
    /// nodes; the engine still injects/reads the same `(node, port)`, now the gi/go node.
    pub(crate) fn ensure_group_io(&self, spec: &octans_core::BodySpec) -> octans_core::BodySpec {
        use octans_core::{GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
        if spec
            .nodes
            .iter()
            .any(|n| n.type_id == GROUP_INPUT_TYPE || n.type_id == GROUP_OUTPUT_TYPE)
        {
            return spec.clone();
        }
        // Build inner nodes once to resolve each boundary's concrete type.
        let built: Vec<Option<Box<dyn octans_core::Node>>> = spec
            .nodes
            .iter()
            .map(|ns| self.node_registry.build(&ns.type_id, &ns.config))
            .collect();
        let ty_of = |node: usize, port: &str, is_input: bool| -> String {
            built
                .get(node)
                .and_then(|o| o.as_ref())
                .and_then(|n| {
                    let ports = if is_input { n.inputs() } else { n.outputs() };
                    ports.into_iter().find(|p| p.name == port)
                })
                .map(|p| p.ty.id.to_string())
                .unwrap_or_else(|| "octans.f64".to_string())
        };
        let gi_ports: Vec<serde_json::Value> = spec
            .inputs
            .iter()
            .map(|b| serde_json::json!({ "name": b.name, "elem": ty_of(b.node, &b.port, true) }))
            .collect();
        let go_ports: Vec<serde_json::Value> = spec
            .outputs
            .iter()
            .map(|b| serde_json::json!({ "name": b.name, "elem": ty_of(b.node, &b.port, false) }))
            .collect();
        let (gi, go) = (spec.nodes.len(), spec.nodes.len() + 1);

        let mut doc = serde_json::to_value(spec).unwrap();
        let obj = doc.as_object_mut().unwrap();
        let nodes = obj.get_mut("nodes").unwrap().as_array_mut().unwrap();
        nodes
            .push(serde_json::json!({ "type": GROUP_INPUT_TYPE, "config": { "ports": gi_ports } }));
        nodes.push(
            serde_json::json!({ "type": GROUP_OUTPUT_TYPE, "config": { "ports": go_ports } }),
        );
        let edges = obj
            .entry("edges")
            .or_insert_with(|| serde_json::json!([]))
            .as_array_mut()
            .unwrap();
        for b in &spec.inputs {
            edges.push(
                serde_json::json!({ "from": gi, "from_port": b.name, "to": b.node, "to_port": b.port }),
            );
        }
        for b in &spec.outputs {
            edges.push(
                serde_json::json!({ "from": b.node, "from_port": b.port, "to": go, "to_port": b.name }),
            );
        }
        *obj.get_mut("inputs").unwrap() = serde_json::to_value(
            spec.inputs
                .iter()
                .map(|b| serde_json::json!({ "name": b.name, "node": gi, "port": b.name }))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        *obj.get_mut("outputs").unwrap() = serde_json::to_value(
            spec.outputs
                .iter()
                .map(|b| serde_json::json!({ "name": b.name, "node": go, "port": b.name }))
                .collect::<Vec<_>>(),
        )
        .unwrap();
        serde_json::from_value(doc).expect("group-io body is valid")
    }

    /// The inverse of [`ensure_group_io`]: resolve each boundary through its Group I/O node back to
    /// the real inner `(node, port)` it forwards to/from, then drop the gi/go nodes and re-index.
    /// Used where the older boundary-endpoint form is needed (e.g. comparing a captured body to a
    /// gi/go-form template). A boundary whose gi/go socket is unwired is dropped (no inner endpoint).
    pub(crate) fn strip_group_io(&self, spec: &octans_core::BodySpec) -> octans_core::BodySpec {
        use octans_core::{GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
        let gio: Vec<usize> = spec
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.type_id == GROUP_INPUT_TYPE || n.type_id == GROUP_OUTPUT_TYPE)
            .map(|(i, _)| i)
            .collect();
        if gio.is_empty() {
            return spec.clone();
        }
        // Resolve an input boundary (gi, port) → first inner consumer of that gi output.
        let resolve_in = |node: usize, port: &str| -> Option<(usize, String)> {
            spec.edges
                .iter()
                .find(|e| e.from == node && e.from_port == port)
                .map(|e| (e.to, e.to_port.clone()))
        };
        // Resolve an output boundary (go, port) → the inner source feeding that go input.
        let resolve_out = |node: usize, port: &str| -> Option<(usize, String)> {
            spec.edges
                .iter()
                .find(|e| e.to == node && e.to_port == port)
                .map(|e| (e.from, e.from_port.clone()))
        };
        // New node list = everything except gi/go, with an old→new index remap.
        let mut remap = std::collections::HashMap::new();
        let mut nodes = Vec::new();
        for (i, n) in spec.nodes.iter().enumerate() {
            if gio.contains(&i) {
                continue;
            }
            remap.insert(i, nodes.len());
            nodes.push(n.clone());
        }
        let inputs: Vec<_> = spec
            .inputs
            .iter()
            .filter_map(|b| {
                let (n, p) = resolve_in(b.node, &b.port)?;
                Some(octans_core::BoundarySpec {
                    name: b.name.clone(),
                    node: *remap.get(&n)?,
                    port: p,
                })
            })
            .collect();
        let outputs: Vec<_> = spec
            .outputs
            .iter()
            .filter_map(|b| {
                let (n, p) = resolve_out(b.node, &b.port)?;
                Some(octans_core::BoundarySpec {
                    name: b.name.clone(),
                    node: *remap.get(&n)?,
                    port: p,
                })
            })
            .collect();
        let edges: Vec<_> = spec
            .edges
            .iter()
            .filter(|e| !gio.contains(&e.from) && !gio.contains(&e.to))
            .filter_map(|e| {
                Some(octans_core::EdgeSpec {
                    from: *remap.get(&e.from)?,
                    from_port: e.from_port.clone(),
                    to: *remap.get(&e.to)?,
                    to_port: e.to_port.clone(),
                })
            })
            .collect();
        let defaults: Vec<_> = spec
            .defaults
            .iter()
            .filter_map(|d| {
                Some(octans_core::DefaultSpec {
                    node: *remap.get(&d.node)?,
                    port: d.port.clone(),
                    value: d.value.clone(),
                })
            })
            .collect();
        octans_core::BodySpec {
            nodes,
            edges,
            inputs,
            outputs,
            defaults,
            portals: Vec::new(),
        }
    }

    /// Convert every template to the Group I/O form (idempotent). Run on scene build / load so the
    /// editor always sees zone interfaces as real nodes.
    pub(crate) fn migrate_templates_to_group_io(&mut self) {
        let converted: Vec<(String, octans_core::BodySpec)> = self
            .templates
            .iter()
            .map(|(n, s)| (n.clone(), self.ensure_group_io(s)))
            .collect();
        self.templates = converted;
    }

    /// Create a fresh, minimal PRIVATE body: a Group Input → Group Output passthrough (1-in/1-out
    /// `value`). Auto-named, tracked in `private_bodies`, never surfaced as a reusable Group.
    pub(crate) fn fresh_zone_body(&mut self) -> usize {
        self.template_counter += 1;
        let name = format!("·zone{}", self.template_counter);
        let spec: octans_core::BodySpec = serde_json::from_value(serde_json::json!({
            "nodes": [
                { "type": "octans.core.group_input",  "config": { "ports": [{ "name": "value", "elem": "octans.f64" }] } },
                { "type": "octans.core.group_output", "config": { "ports": [{ "name": "value", "elem": "octans.f64" }] } },
            ],
            "edges": [ { "from": 0, "from_port": "value", "to": 1, "to_port": "value" } ],
            "inputs":  [ { "name": "value", "node": 0, "port": "value" } ],
            "outputs": [ { "name": "value", "node": 1, "port": "value" } ],
        }))
        .expect("blank body is valid");
        self.private_bodies.insert(name.clone());
        self.templates.push((name, spec));
        self.templates.len() - 1
    }

    /// Build a fresh PRIVATE body whose boundary signature MATCHES container `id`'s existing cases:
    /// a Group Input carrying the switch's (non-`select`) inputs and a Group Output carrying its
    /// outputs, with the middle left EMPTY — you enter it and wire the gi/go sockets up. Returns
    /// the new body's template index, or `None` if the container node is gone.
    pub(crate) fn matching_case_body(&mut self, id: usize) -> Option<usize> {
        let node = self.graph.node(octans_core::NodeId(id))?;
        let control: std::collections::HashSet<&str> =
            node.control_ports().iter().copied().collect();
        let gi_ports: Vec<serde_json::Value> = node
            .inputs()
            .into_iter()
            .filter(|p| !control.contains(p.name))
            .map(|p| serde_json::json!({ "name": p.name, "elem": p.ty.id }))
            .collect();
        let go_ports: Vec<serde_json::Value> = node
            .outputs()
            .into_iter()
            .map(|p| serde_json::json!({ "name": p.name, "elem": p.ty.id }))
            .collect();
        let inputs: Vec<serde_json::Value> = gi_ports
            .iter()
            .map(|p| serde_json::json!({ "name": p["name"], "node": 0, "port": p["name"] }))
            .collect();
        let outputs: Vec<serde_json::Value> = go_ports
            .iter()
            .map(|p| serde_json::json!({ "name": p["name"], "node": 1, "port": p["name"] }))
            .collect();
        let spec: octans_core::BodySpec = serde_json::from_value(serde_json::json!({
            "nodes": [
                { "type": "octans.core.group_input",  "config": { "ports": gi_ports } },
                { "type": "octans.core.group_output", "config": { "ports": go_ports } },
            ],
            "edges": [],
            "inputs": inputs,
            "outputs": outputs,
        }))
        .ok()?;

        self.template_counter += 1;
        let name = format!("·zone{}", self.template_counter);
        self.private_bodies.insert(name.clone());
        self.templates.push((name, spec));
        Some(self.templates.len() - 1)
    }

    /// Place a zone (loop/switch/group/…) with fresh, INDEPENDENT private bodies — one per branch
    /// for switches, one for loops/maps/groups. You then double-click/Tab in and add nodes
    /// directly; no template to create or pick. This is how containers exist on the fly.
    pub fn add_blank_zone(&mut self, kind: &str) {
        // Nested composites ARE representable now: a composite node in a body serializes its
        // `{branches, count}` config (graph_to_body), the branch templates live in the global set,
        // and every lowering path uses composite-aware factories — so a loop/group/switch can be
        // built inside another composite's body and survives exit + re-entry.
        match kind {
            // Switches: each case is its OWN body so editing one never touches the others.
            "branch_switch" => {
                let (a, b) = (self.fresh_zone_body(), self.fresh_zone_body());
                self.add_branch_switch(a, b);
            }
            "bool_switch" => {
                let (a, b) = (self.fresh_zone_body(), self.fresh_zone_body());
                self.add_bool_switch(a, b);
            }
            "strategy" => {
                let (a, b) = (self.fresh_zone_body(), self.fresh_zone_body());
                self.add_strategy(a, b);
            }
            k => {
                let idx = self.fresh_zone_body();
                self.add_composite(k, idx);
            }
        }
    }

    pub(crate) fn build_composite(
        &self,
        kind: &str,
        template: &str,
        count: usize,
    ) -> Option<Box<dyn Node>> {
        let (name, spec) = self.templates.iter().find(|(n, _)| n == template)?;
        let facs = self.lowering_factories();
        let tpl = GroupTemplate::from_spec(name, spec.clone(), facs, self.graph.registry()).ok()?;
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Option<Box<dyn Node>> {
            match kind {
                "map" => Some(Box::new(Map::group(&tpl))),
                "loop" => Some(Box::new(Loop::group(count, &tpl))),
                "sim" => Some(Box::new(octans_core::SimZone::group(&tpl))),
                "group" => Some(Box::new(octans_core::GroupNode::group(&tpl))),
                _ => None,
            }
        }))
        .ok()
        .flatten()
    }

    /// Build a Strategy whose variants are two named templates (used by placement and by redo).
    /// Construction is wrapped in catch_unwind: the builder asserts matching boundary signatures,
    /// and a mismatch must surface as an error message, not a crash.
    pub(crate) fn build_strategy(
        &self,
        ta: &str,
        tb: &str,
    ) -> Option<(Box<dyn Node>, octans_core::StrategyHandle)> {
        self.build_strategy_n(&[ta.to_string(), tb.to_string()])
    }

    /// Build a Strategy over ANY number of named template variants (>= 1, same signatures).
    pub(crate) fn build_strategy_n(
        &self,
        names: &[String],
    ) -> Option<(Box<dyn Node>, octans_core::StrategyHandle)> {
        fn leak(s: &str) -> &'static str {
            Box::leak(s.to_string().into_boxed_str())
        }
        let facs = self.lowering_factories();
        let mut tpls = Vec::new();
        for name in names {
            let (n, spec) = self.templates.iter().find(|(t, _)| t == name)?;
            tpls.push((
                leak(n),
                GroupTemplate::from_spec(n, spec.clone(), facs.clone(), self.graph.registry())
                    .ok()?,
            ));
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut builder = octans_core::Strategy::builder();
            for (name, tpl) in &tpls {
                builder = builder.group(name, tpl);
            }
            let strat = builder.build();
            let handle = strat.handle();
            (Box::new(strat) as Box<dyn Node>, handle)
        }))
        .ok()
    }

    /// Build a BranchSwitch (Mindstorms-style tabbed switch) whose branches are two named
    /// templates. catch_unwind: the builder asserts matching boundary signatures.
    pub(crate) fn build_branch_switch(&self, ta: &str, tb: &str) -> Option<Box<dyn Node>> {
        self.build_branch_switch_n(&[ta.to_string(), tb.to_string()])
    }

    /// Build a BranchSwitch over ANY number of named template branches (>= 1, same signatures).
    pub(crate) fn build_branch_switch_n(&self, names: &[String]) -> Option<Box<dyn Node>> {
        fn leak(s: &str) -> &'static str {
            Box::leak(s.to_string().into_boxed_str())
        }
        let facs = self.lowering_factories();
        let mut tpls = Vec::new();
        for name in names {
            let (n, spec) = self.templates.iter().find(|(t, _)| t == name)?;
            tpls.push((
                leak(n),
                GroupTemplate::from_spec(n, spec.clone(), facs.clone(), self.graph.registry())
                    .ok()?,
            ));
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut builder = octans_core::BranchSwitch::builder();
            for (name, tpl) in &tpls {
                builder = builder.group(name, tpl);
            }
            Box::new(builder.build()) as Box<dyn Node>
        }))
        .ok()
    }

    /// Build a BoolSwitch (if/else zone) over exactly two named template branches (false, true).
    pub(crate) fn build_bool_switch_n(&self, names: &[String]) -> Option<Box<dyn Node>> {
        fn leak(s: &str) -> &'static str {
            Box::leak(s.to_string().into_boxed_str())
        }
        if names.len() != 2 {
            return None;
        }
        let facs = self.lowering_factories();
        let mut tpls = Vec::new();
        for name in names {
            let (n, spec) = self.templates.iter().find(|(t, _)| t == name)?;
            tpls.push((
                leak(n),
                GroupTemplate::from_spec(n, spec.clone(), facs.clone(), self.graph.registry())
                    .ok()?,
            ));
        }
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut builder = octans_core::BoolSwitch::builder();
            for (name, tpl) in &tpls {
                builder = builder.group(name, tpl);
            }
            Box::new(builder.build()) as Box<dyn Node>
        }))
        .ok()
    }

    /// Place a BranchSwitch over templates `a`/`b`: a `select` data input picks which branch
    /// runs each tick (recorded, undoable; the inspector shows the branches as tabs).
    pub fn add_branch_switch(&mut self, a: usize, b: usize) {
        let (Some((na, sa)), Some((nb, sb))) = (self.templates.get(a), self.templates.get(b))
        else {
            return;
        };
        let names = |v: &[BoundarySpec]| {
            let mut n: Vec<String> = v.iter().map(|b| b.name.clone()).collect();
            n.sort();
            n
        };
        if names(&sa.inputs) != names(&sb.inputs) || names(&sa.outputs) != names(&sb.outputs) {
            self.edit_error = Some("branches need matching boundary port names".into());
            return;
        }
        let (na, nb) = (na.clone(), nb.clone());
        let Some(node) = self.build_branch_switch(&na, &nb) else {
            self.edit_error = Some("branches' port types don't match".into());
            return;
        };
        let id = self.graph.add_boxed(node);
        self.composite_branches.insert(
            id.0,
            crate::CompositeInfo {
                kind: "branch_switch".into(),
                branches: vec![na.clone(), nb.clone()],
                count: 0,
                labels: Vec::new(),
            },
        );
        self.push_edit(EditAction::AddComposite {
            id: id.0,
            kind: "branch_switch".to_string(),
            template: na,
            count: 0,
            template_b: Some(nb),
        });
        self.rebuild_after_edit();
    }

    /// Place a BoolSwitch (if/else zone) over templates `a`/`b`: a `select: bool` input picks the
    /// false (a) or true (b) branch each tick (recorded, undoable; tabs read false/true).
    pub fn add_bool_switch(&mut self, a: usize, b: usize) {
        let (Some((na, sa)), Some((nb, sb))) = (self.templates.get(a), self.templates.get(b))
        else {
            return;
        };
        let names = |v: &[BoundarySpec]| {
            let mut n: Vec<String> = v.iter().map(|b| b.name.clone()).collect();
            n.sort();
            n
        };
        if names(&sa.inputs) != names(&sb.inputs) || names(&sa.outputs) != names(&sb.outputs) {
            self.edit_error = Some("branches need matching boundary port names".into());
            return;
        }
        let (na, nb) = (na.clone(), nb.clone());
        let Some(node) = self.build_bool_switch_n(&[na.clone(), nb.clone()]) else {
            self.edit_error = Some("branches' port types don't match".into());
            return;
        };
        let id = self.graph.add_boxed(node);
        self.composite_branches.insert(
            id.0,
            crate::CompositeInfo {
                kind: "bool_switch".into(),
                branches: vec![na.clone(), nb.clone()],
                count: 0,
                labels: Vec::new(),
            },
        );
        self.push_edit(EditAction::AddComposite {
            id: id.0,
            kind: "bool_switch".to_string(),
            template: na,
            count: 0,
            template_b: Some(nb),
        });
        self.rebuild_after_edit();
    }

    /// Place a Strategy over templates `a`/`b` (recorded, undoable; shows up in the Pyxis panel).
    pub fn add_strategy(&mut self, a: usize, b: usize) {
        let (Some((na, sa)), Some((nb, sb))) = (self.templates.get(a), self.templates.get(b))
        else {
            return;
        };
        let names = |v: &[BoundarySpec]| {
            let mut n: Vec<String> = v.iter().map(|b| b.name.clone()).collect();
            n.sort();
            n
        };
        if names(&sa.inputs) != names(&sb.inputs) || names(&sa.outputs) != names(&sb.outputs) {
            self.edit_error = Some("strategy variants need matching boundary port names".into());
            return;
        }
        let (na, nb) = (na.clone(), nb.clone());
        let Some((node, handle)) = self.build_strategy(&na, &nb) else {
            self.edit_error = Some("variants' port types don't match".into());
            return;
        };
        let id = self.graph.add_boxed(node);
        self.strategies.push((id, handle));
        self.composite_branches.insert(
            id.0,
            crate::CompositeInfo {
                kind: "strategy".into(),
                branches: vec![na.clone(), nb.clone()],
                count: 0,
                labels: Vec::new(),
            },
        );
        self.push_edit(EditAction::AddComposite {
            id: id.0,
            kind: "strategy".to_string(),
            template: na,
            count: 0,
            template_b: Some(nb),
        });
        self.rebuild_after_edit();
    }

    /// Place a Map or Loop over template `idx` as a single node (recorded, undoable).
    pub fn add_composite(&mut self, kind: &str, idx: usize) {
        let Some((name, spec)) = self.templates.get(idx).cloned() else {
            return;
        };
        // Loop pairs boundary outputs back into inputs, so the counts must match (multi-value
        // loop-through is fine; pairwise types are checked at construction).
        if kind == "loop" && (spec.inputs.is_empty() || spec.inputs.len() != spec.outputs.len()) {
            self.edit_error = Some(format!(
                "loop needs matching in/out counts (this template is {}-in/{}-out)",
                spec.inputs.len(),
                spec.outputs.len()
            ));
            return;
        }
        let Some(node) = self.build_composite(kind, &name, self.loop_count) else {
            self.edit_error = Some("template no longer lowers".into());
            return;
        };
        let id = self.graph.add_boxed(node);
        self.composite_branches.insert(
            id.0,
            crate::CompositeInfo {
                kind: kind.to_string(),
                branches: vec![name.clone()],
                count: self.loop_count,
                labels: Vec::new(),
            },
        );
        self.push_edit(EditAction::AddComposite {
            id: id.0,
            kind: kind.to_string(),
            template: name,
            count: self.loop_count,
            template_b: None,
        });
        self.rebuild_after_edit();
    }

    /// The palette's "templates" section.
    pub(crate) fn templates_section(&mut self, ui: &mut egui::Ui) {
        ui.strong("templates");
        let sel_n = self.sel_set.len();
        let mut capture = false;
        let mut action: Option<(&'static str, usize)> = None;

        if sel_n > 0 {
            if ui
                .button(format!("⬛ capture {sel_n} selected as template"))
                .clicked()
            {
                capture = true;
            }
        } else {
            ui.weak("shift-click nodes, then capture them as a template");
        }
        let specs: Vec<(String, octans_core::BodySpec)> = self.templates.clone();
        for (i, (name, spec)) in specs.iter().enumerate() {
            // Private zone bodies (a loop/switch case) aren't reusable Groups — hide them here.
            if self.private_bodies.contains(name) {
                continue;
            }
            ui.horizontal(|ui| {
                ui.strong(name);
                ui.weak(format!(
                    "{}n {}in {}out",
                    spec.nodes.len(),
                    spec.inputs.len(),
                    spec.outputs.len()
                ));
                if ui
                    .small_button("▣")
                    .on_hover_text("place as ONE group node (Tab opens it)")
                    .clicked()
                {
                    action = Some(("group", i));
                }
                if ui
                    .small_button("⇩")
                    .on_hover_text("inline the nodes into the canvas (as a zone frame)")
                    .clicked()
                {
                    action = Some(("inline", i));
                }
                if ui
                    .small_button("∥ map")
                    .on_hover_text("data-parallel fan-out over vectors")
                    .clicked()
                {
                    action = Some(("map", i));
                }
                if ui
                    .small_button("🔁 loop")
                    .on_hover_text("apply N times (repeat zone) — iteration count in 🔧")
                    .clicked()
                {
                    action = Some(("loop", i));
                }
                if ui
                    .small_button("🔀 switch")
                    .on_hover_text(
                        "a `select` input picks which case runs — cases start as this \
                         template; add/swap branches in 🔧",
                    )
                    .clicked()
                {
                    action = Some(("branch_switch", i));
                }
                if ui
                    .small_button("🔘 if/else")
                    .on_hover_text(
                        "a boolean switch: a `select: bool` input picks the false or true \
                         branch — both start as this template (edit in 🔧)",
                    )
                    .clicked()
                {
                    action = Some(("bool_switch", i));
                }
                if ui
                    .small_button("⚖ strategy")
                    .on_hover_text(
                        "a Pyxis-tunable node — variants start as this template; add/swap \
                         them in 🔧",
                    )
                    .clicked()
                {
                    action = Some(("strategy", i));
                }
            });
            egui::CollapsingHeader::new("peek inside")
                .id_salt(("tpl-preview", i))
                .show(ui, |ui| {
                    self.body_preview(ui, spec, 100.0);
                });
        }

        // --- zones: each frame on the canvas is an editable body — sync it back ---
        if !self.group_frames.is_empty() {
            ui.separator();
            ui.strong("zones");
            let mut zone_action: Option<(&'static str, usize)> = None;
            for (i, (name, members)) in self.group_frames.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(format!("⬛ {name}"));
                    ui.weak(format!("{} nodes", members.len()));
                    if ui
                        .small_button("♻ sync")
                        .on_hover_text(
                            "re-capture this zone's nodes into its template and rebuild every                              composite using it (not undoable)",
                        )
                        .clicked()
                    {
                        zone_action = Some(("sync", i));
                    }
                    if ui
                        .small_button("➕ sel")
                        .on_hover_text("add the selected nodes to this zone")
                        .clicked()
                    {
                        zone_action = Some(("add", i));
                    }
                    if ui
                        .small_button("➖ sel")
                        .on_hover_text("remove the selected nodes from this zone")
                        .clicked()
                    {
                        zone_action = Some(("remove", i));
                    }
                });
            }
            match zone_action {
                Some(("sync", i)) => self.sync_zone(i),
                Some(("add", i)) => self.zone_add_selected(i),
                Some(("remove", i)) => self.zone_remove_selected(i),
                _ => {}
            }
        }

        if let Some(("branch_switch", i)) = action {
            self.add_branch_switch(i, i);
            action = None;
        }
        if let Some(("bool_switch", i)) = action {
            self.add_bool_switch(i, i);
            action = None;
        }
        if let Some(("strategy", i)) = action {
            self.add_strategy(i, i);
            action = None;
        }
        if capture {
            self.capture_selection();
        }
        match action {
            Some(("inline", i)) => self.instantiate_template(i),
            Some((kind, i)) => self.add_composite(kind, i),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::{Shape, TOMBSTONE_TYPE};

    fn round_trip(kind: SceneKind, file: &str) -> OctansApp {
        let path = std::env::temp_dir().join(file);
        let mut app = OctansApp::from_scene(kind);
        app.graph_path = path.to_string_lossy().into_owned();
        app.save_graph();
        assert!(
            app.io_status.as_deref().unwrap_or("").starts_with("saved"),
            "{:?}",
            app.io_status
        );
        let mut app2 = OctansApp::from_scene(SceneKind::Diagnostics);
        app2.graph_path = app.graph_path.clone();
        app2.load_graph();
        let _ = std::fs::remove_file(&app.graph_path);
        assert!(
            app2.io_status
                .as_deref()
                .unwrap_or("")
                .starts_with("loaded"),
            "{:?}",
            app2.io_status
        );
        app2
    }

    /// The loops demo — two Loop composites, a group frame, a feedback pair, LogFmt — survives
    /// File save → load: composites rebuild from their baked branch/count configs + templates,
    /// and the reloaded engine computes the same values.
    #[test]
    fn save_load_round_trips_loop_composites_and_zones() {
        let mut app = round_trip(SceneKind::Loops, "octans_test_loops_roundtrip.json");
        assert_eq!(app.templates.len(), 2);
        assert_eq!(app.composite_branches.len(), 2);
        assert_eq!(app.group_frames.len(), 1);
        assert_eq!(app.graph.feedbacks().count(), 1);

        let fib = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap();
        let t = app
            .engine
            .as_mut()
            .expect("recompiled")
            .run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);
        assert_eq!(
            t.output(fib, "s").and_then(|v| v.downcast_ref::<f64>()),
            Some(&5.0)
        );
        assert!(!t.diagnostics.is_empty(), "LogFmt reloaded and logs");
    }

    /// The branches demo — a BranchSwitch composite — survives save → load and still routes.
    #[test]
    fn save_load_round_trips_a_branch_switch() {
        let mut app = round_trip(SceneKind::Branches, "octans_test_branches_roundtrip.json");
        assert_eq!(app.templates.len(), 2);
        let info = app.composite_branches.values().next().unwrap();
        assert_eq!(info.kind, "branch_switch");
        let t = app
            .engine
            .as_mut()
            .expect("recompiled")
            .run_tick(&app.graph);
        assert!(t.ok(), "{:?}", t.faults);
    }

    /// Two inverts wired in a chain, selected → captured. The unconnected required input and the
    /// unconsumed output become the template's 1-in/1-out boundary.
    fn app_with_invert_template() -> (OctansApp, usize, usize) {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let a = app.add_node_from_catalog("octans.image.invert").unwrap();
        let b = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.try_connect(a, "image", b, "image"));
        // Feed the chain from the scene's camera so the whole graph compiles; the crossing edge
        // becomes the captured template's boundary input.
        let cam = octans_core::NodeId(0);
        assert!(app.try_connect(cam, "frame", a, "image"));
        app.sel_set.insert(a.0);
        app.sel_set.insert(b.0);
        app.capture_selection();
        assert_eq!(app.templates.len(), 1, "{:?}", app.edit_error);
        let spec = &app.templates[0].1;
        assert_eq!((spec.inputs.len(), spec.outputs.len()), (1, 1));
        (app, a.0, b.0)
    }

    #[test]
    fn capture_instantiate_and_undo() {
        let (mut app, _, _) = app_with_invert_template();
        let before = app.graph.node_count();
        app.instantiate_template(0);
        assert_eq!(app.graph.node_count(), before + 2, "two nodes inlined");
        let inlined = octans_core::NodeId(before);
        assert_eq!(
            app.graph.node(inlined).unwrap().node_type(),
            "octans.image.invert"
        );

        app.undo();
        assert_eq!(app.graph.node(inlined).unwrap().node_type(), TOMBSTONE_TYPE);
        app.redo();
        assert_eq!(
            app.graph.node(inlined).unwrap().node_type(),
            "octans.image.invert"
        );
    }

    #[test]
    fn loop_over_template_runs_and_map_vectorizes() {
        let (mut app, _, _) = app_with_invert_template();

        // Loop: 3 inversions of the camera frame == a single inversion.
        app.loop_count = 3;
        app.add_composite("loop", 0);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        let lp = octans_core::NodeId(app.graph.node_count() - 1);
        assert_eq!(app.graph.node(lp).unwrap().node_type(), "octans.core.loop");
        // inputs()[0] is now the "count" socket; the loop-through boundary is the next one.
        let in_name = app
            .graph
            .node(lp)
            .unwrap()
            .inputs()
            .into_iter()
            .find(|p| p.name != "count")
            .unwrap()
            .name;
        let out_name = app.graph.node(lp).unwrap().outputs()[0].name;
        let cam = octans_core::NodeId(0); // the diagnostics scene's camera
        assert!(app.try_connect(cam, "frame", lp, in_name));

        let engine = app.engine.as_mut().expect("compiles");
        let tick = engine.run_tick(&app.graph);
        let looped = tick
            .output(lp, out_name)
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .clone();
        let src = tick
            .output(cam, "frame")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .clone();
        // The template body is two chained inverts, so each iteration is a double-inversion:
        // 3 iterations = 6 inversions = identity.
        assert_eq!(looped.px, src.px, "3 × (invert∘invert) = identity");

        // Map: the same template's boundary ports come out vectorized.
        app.add_composite("map", 0);
        let mp = octans_core::NodeId(app.graph.node_count() - 1);
        assert_eq!(app.graph.node(mp).unwrap().node_type(), "octans.core.map");
        assert!(matches!(
            app.graph.node(mp).unwrap().inputs()[0].ty.shape,
            Shape::Vector(_)
        ));

        // Loop undo tombstones it; redo rebuilds from the stored BodySpec.
        app.undo(); // remove map
        app.undo(); // undo the loop's input wire
        app.undo(); // remove loop
        assert_eq!(app.graph.node(lp).unwrap().node_type(), TOMBSTONE_TYPE);
        app.redo();
        assert_eq!(app.graph.node(lp).unwrap().node_type(), "octans.core.loop");
    }

    #[test]
    fn strategy_from_templates_is_tunable_and_switchable() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = octans_core::NodeId(0);

        // Two rival single-node detect templates with identical boundaries (image_0 in/out):
        // an invert, and a gamma(1.0) which is the identity.
        let inv = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.try_connect(cam, "frame", inv, "image"));
        app.sel_set.insert(inv.0);
        app.capture_selection();
        app.sel_set.clear();
        let gam = app.add_node_from_catalog("octans.image.gamma").unwrap();
        assert!(app.try_connect(cam, "frame", gam, "image"));
        app.sel_set.insert(gam.0);
        app.capture_selection();
        app.sel_set.clear();
        assert_eq!(app.templates.len(), 2, "{:?}", app.edit_error);

        app.add_strategy(0, 1);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        assert_eq!(app.strategies.len(), 1, "shows up in the Pyxis panel");
        let (sid, handle) = app.strategies[0].clone();
        assert!(app.try_connect(cam, "frame", sid, "image_0"));

        // Variant 0 (invert) and variant 1 (gamma=identity) produce different images.
        let engine = app.engine.as_mut().expect("compiles");
        let t0 = engine.run_tick(&app.graph);
        let inv_px = t0
            .output(sid, "image_0")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .px
            .clone();
        let src_px = t0
            .output(cam, "frame")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .px
            .clone();
        assert!(inv_px.iter().zip(&src_px).all(|(&a, &s)| a == 255 - s));

        handle.select(1);
        let t1 = app.engine.as_mut().unwrap().run_tick(&app.graph);
        let gam_px = t1
            .output(sid, "image_0")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .px
            .clone();
        assert_eq!(gam_px, src_px, "gamma(1.0) variant is the identity");

        // Undo removes the strategy node AND its Pyxis registration.
        app.undo(); // the cam→strategy wire
        app.undo(); // the strategy itself
        assert!(app.strategies.is_empty());
        assert_eq!(app.graph.node(sid).unwrap().node_type(), TOMBSTONE_TYPE);
    }

    #[test]
    fn instantiation_records_a_visible_group_frame() {
        let (mut app, _, _) = app_with_invert_template();
        assert!(app.group_frames.is_empty());
        let before = app.graph.node_count();
        app.instantiate_template(0);
        assert_eq!(app.group_frames.len(), 1);
        let (name, members) = &app.group_frames[0];
        assert_eq!(name, "group1");
        assert_eq!(
            members,
            &vec![before, before + 1],
            "frame wraps the inlined nodes"
        );
    }

    #[test]
    fn branch_switch_places_runs_and_round_trips_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = octans_core::NodeId(0);
        // branch 0: invert; branch 1: gamma(1.0) = identity — same image_0 boundary.
        let inv = app.add_node_from_catalog("octans.image.invert").unwrap();
        assert!(app.try_connect(cam, "frame", inv, "image"));
        app.sel_set.insert(inv.0);
        app.capture_selection();
        app.sel_set.clear();
        let gam = app.add_node_from_catalog("octans.image.gamma").unwrap();
        assert!(app.try_connect(cam, "frame", gam, "image"));
        app.sel_set.insert(gam.0);
        app.capture_selection();
        app.sel_set.clear();

        app.add_branch_switch(0, 1);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        let sw = octans_core::NodeId(app.graph.node_count() - 1);
        assert_eq!(
            app.graph.node(sw).unwrap().node_type(),
            "octans.core.branch_switch"
        );
        let info = app
            .composite_branches
            .get(&sw.0)
            .expect("branch tabs know their templates");
        assert_eq!(info.kind, "branch_switch");
        assert_eq!(info.branches, ["group1", "group2"]);
        assert!(app.try_connect(cam, "frame", sw, "image_0"));
        // select defaults to 0 (invert); type 1 into the socket → identity branch.
        let e = app.engine.as_mut().unwrap();
        let t0 = e.run_tick(&app.graph);
        let src = t0
            .output(cam, "frame")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .clone();
        let out0 = t0
            .output(sw, "image_0")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .clone();
        assert!(out0.px.iter().zip(&src.px).all(|(&a, &s)| a == 255 - s));

        app.graph
            .set_input_default(sw, "select", octans_core::Value::new(1u32))
            .unwrap();
        let e = app.engine.as_mut().unwrap();
        let t1 = e.run_tick(&app.graph);
        let out1 = t1
            .output(sw, "image_0")
            .unwrap()
            .downcast_ref::<octans_nodes::Image>()
            .unwrap()
            .clone();
        assert_eq!(out1.px, src.px, "branch 1 (gamma 1.0) is the identity");

        // undo the wire + the switch → tab registration cleared; redo restores it.
        app.undo();
        app.undo();
        assert!(!app.composite_branches.contains_key(&sw.0));
        app.redo();
        assert!(app.composite_branches.contains_key(&sw.0));
    }

    #[test]
    fn feedback_pair_places_counts_and_undoes_as_a_pair() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.palette_elem = "octans.f64".to_string();
        app.add_feedback_ui();
        assert_eq!(app.graph.feedbacks().count(), 1);
        let (reader, writer, _) = app.graph.feedbacks().next().unwrap();
        let (reader, writer) = (reader, writer);

        // reader → +1 → writer counter, wired in the editor
        let m = app.add_node_from_catalog("octans.math.math").unwrap();
        assert!(app.try_connect(reader, "value", m, "a"));
        app.graph
            .set_input_default(m, "b", octans_core::Value::new(1.0f64))
            .unwrap();
        assert!(app.try_connect(m, "value", writer, "value"));

        let e = app.engine.as_mut().unwrap();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let t = e.run_tick(&app.graph);
            seen.push(
                *t.output(reader, "value")
                    .unwrap()
                    .downcast_ref::<f64>()
                    .unwrap(),
            );
        }
        assert_eq!(seen, [0.0, 1.0, 2.0]);

        // Deleting either end removes the PAIR (recorded); undo restores both + the record.
        app.delete_node(writer);
        assert_eq!(app.graph.feedbacks().count(), 0);
        assert_eq!(app.graph.node(reader).unwrap().node_type(), TOMBSTONE_TYPE);
        app.undo();
        assert_eq!(app.graph.feedbacks().count(), 1);
        assert_eq!(
            app.graph.node(reader).unwrap().node_type(),
            "octans.core.portal_read"
        );
    }

    #[test]
    fn strategy_guard_rejects_mismatched_boundaries() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let inv = app.add_node_from_catalog("octans.image.invert").unwrap();
        app.sel_set.insert(inv.0);
        app.capture_selection();
        app.sel_set.clear();
        let m = app.add_node_from_catalog("octans.math.math").unwrap();
        app.sel_set.insert(m.0);
        app.capture_selection();
        assert_eq!(app.templates.len(), 2);

        app.add_strategy(0, 1); // image boundary vs value boundary → refused
        assert!(app
            .edit_error
            .as_deref()
            .unwrap_or("")
            .contains("matching boundary"));
        assert!(app.strategies.is_empty());
    }

    #[test]
    fn loop_guard_rejects_wrong_boundary_shape() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let m = app.add_node_from_catalog("octans.math.math").unwrap();
        app.sel_set.insert(m.0);
        app.capture_selection();
        assert_eq!(app.templates.len(), 1);
        let n_before = app.graph.node_count();
        app.add_composite("loop", 0); // 0-in/1-out template → refused, not a panic
        assert!(app
            .edit_error
            .as_deref()
            .unwrap_or("")
            .contains("loop needs"));
        assert_eq!(app.graph.node_count(), n_before, "nothing was added");
    }
}
