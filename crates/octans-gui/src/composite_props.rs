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

/// The ports `(name, type-id)` of a Group I/O node in a body spec (read from its config).
fn spec_group_ports(spec: &octans_core::BodySpec, idx: usize) -> Vec<(String, String)> {
    spec.nodes
        .get(idx)
        .and_then(|n| n.config.get("ports"))
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| {
                    Some((
                        p.get("name")?.as_str()?.to_string(),
                        p.get("elem")?.as_str()?.to_string(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Write a Group I/O node's port set back into its config.
fn set_spec_group_ports(spec: &mut octans_core::BodySpec, idx: usize, ports: &[(String, String)]) {
    if let Some(n) = spec.nodes.get_mut(idx) {
        n.config = serde_json::json!({
            "ports": ports.iter()
                .map(|(nm, e)| serde_json::json!({ "name": nm, "elem": e }))
                .collect::<Vec<_>>()
        });
    }
}

/// Re-derive a body's boundary lists from its Group Input / Output node ports (the interface).
fn rederive_boundaries(spec: &mut octans_core::BodySpec, gi: Option<usize>, go: Option<usize>) {
    if let Some(gi) = gi {
        spec.inputs = spec_group_ports(spec, gi)
            .into_iter()
            .map(|(n, _)| octans_core::BoundarySpec {
                name: n.clone(),
                node: gi,
                port: n,
            })
            .collect();
    }
    if let Some(go) = go {
        spec.outputs = spec_group_ports(spec, go)
            .into_iter()
            .map(|(n, _)| octans_core::BoundarySpec {
                name: n.clone(),
                node: go,
                port: n,
            })
            .collect();
    }
}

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
            "bool_switch" => self.build_bool_switch_n(&info.branches),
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

    /// Duplicate a placed composite (Map/Loop/Group/Switch/Strategy). Composites carry no serde
    /// config, so the plain factory path fails ("no factory"); rebuild from the `CompositeInfo`
    /// instead. PRIVATE zone bodies are cloned (the copy edits independently); named group
    /// templates are shared (they're the reusable definition). Records one `AddCompositeFull`.
    pub(crate) fn duplicate_composite(&mut self, id: usize) -> Option<NodeId> {
        let src = self.composite_branches.get(&id)?.clone();
        let mut branches = Vec::with_capacity(src.branches.len());
        for b in &src.branches {
            if self.private_bodies.contains(b) {
                if let Some(spec) = self
                    .templates
                    .iter()
                    .find(|(n, _)| n == b)
                    .map(|(_, s)| s.clone())
                {
                    self.template_counter += 1;
                    let name = format!("·zone{}", self.template_counter);
                    self.templates.push((name.clone(), spec));
                    self.private_bodies.insert(name.clone());
                    branches.push(name);
                } else {
                    branches.push(b.clone());
                }
            } else {
                branches.push(b.clone());
            }
        }
        let info = CompositeInfo {
            kind: src.kind,
            branches,
            count: src.count,
            labels: src.labels,
        };
        let node: Box<dyn octans_core::Node> = match info.kind.as_str() {
            "strategy" => {
                let (node, handle) = self.build_strategy_n(&info.branches)?;
                let nid = self.graph.add_boxed(node);
                self.strategies.push((nid, handle));
                self.composite_branches.insert(nid.0, info.clone());
                self.push_edit(EditAction::AddCompositeFull { id: nid.0, info });
                self.rebuild_after_edit();
                return Some(nid);
            }
            "branch_switch" => self.build_branch_switch_n(&info.branches)?,
            "bool_switch" => self.build_bool_switch_n(&info.branches)?,
            kind => self.build_composite(kind, info.branches.first()?, info.count)?,
        };
        let nid = self.graph.add_boxed(node);
        self.composite_branches.insert(nid.0, info.clone());
        self.push_edit(EditAction::AddCompositeFull { id: nid.0, info });
        self.rebuild_after_edit();
        Some(nid)
    }

    /// Capture the composite nodes in a (sorted) selection for the clipboard: each one's slot in
    /// the flat clipboard spec, its `CompositeInfo`, and the PRIVATE (zone) body specs it uses —
    /// so paste can re-register those and rebuild the closure-backed node.
    pub(crate) fn capture_clip_composites(
        &self,
        sel_sorted: &[usize],
    ) -> Vec<crate::ClipComposite> {
        let mut out = Vec::new();
        for (local, &gid) in sel_sorted.iter().enumerate() {
            if let Some(info) = self.composite_branches.get(&gid) {
                let bodies = info
                    .branches
                    .iter()
                    .filter(|b| self.private_bodies.contains(*b))
                    .filter_map(|b| {
                        self.templates
                            .iter()
                            .find(|(n, _)| n == b)
                            .map(|(n, s)| (n.clone(), s.clone()))
                    })
                    .collect();
                out.push(crate::ClipComposite {
                    local,
                    info: info.clone(),
                    bodies,
                });
            }
        }
        out
    }

    /// Rebuild a clipboard composite into a fresh graph slot: re-register its private bodies under
    /// new names, build the node, and register its bookkeeping. Returns the new id + the
    /// `AddCompositeFull` action (for the paste Compound) — does NOT push/undo or rebuild itself.
    pub(crate) fn instantiate_clip_composite(
        &mut self,
        cc: &crate::ClipComposite,
    ) -> Option<(NodeId, EditAction)> {
        let mut branches = Vec::with_capacity(cc.info.branches.len());
        for b in &cc.info.branches {
            if let Some((_, spec)) = cc.bodies.iter().find(|(n, _)| n == b) {
                self.template_counter += 1;
                let name = format!("·zone{}", self.template_counter);
                self.templates.push((name.clone(), spec.clone()));
                self.private_bodies.insert(name.clone());
                branches.push(name);
            } else {
                // A named (shared) template — reference it if present, else carry a fresh copy.
                branches.push(b.clone());
            }
        }
        let info = CompositeInfo {
            kind: cc.info.kind.clone(),
            branches,
            count: cc.info.count,
            labels: cc.info.labels.clone(),
        };
        let node: Box<dyn octans_core::Node> = match info.kind.as_str() {
            "strategy" => {
                let (node, handle) = self.build_strategy_n(&info.branches)?;
                let nid = self.graph.add_boxed(node);
                self.strategies.push((nid, handle));
                self.composite_branches.insert(nid.0, info.clone());
                return Some((nid, EditAction::AddCompositeFull { id: nid.0, info }));
            }
            "branch_switch" => self.build_branch_switch_n(&info.branches)?,
            "bool_switch" => self.build_bool_switch_n(&info.branches)?,
            kind => self.build_composite(kind, info.branches.first()?, info.count)?,
        };
        let nid = self.graph.add_boxed(node);
        self.composite_branches.insert(nid.0, info.clone());
        Some((nid, EditAction::AddCompositeFull { id: nid.0, info }))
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

    /// Append a new, empty case to a multi-case composite (switch/strategy) — the "➕ add case"
    /// action, callable outside the props panel (the UI button and the UI-probe both use this). The
    /// case gets a fresh independent body whose boundary signature matches the existing cases, so
    /// the composite rebuilds instead of panicking. Returns whether a case was added.
    pub(crate) fn add_composite_case(&mut self, cid: usize) -> bool {
        let Some(info) = self.composite_branches.get(&cid).cloned() else {
            return false;
        };
        let Some(idx) = self.matching_case_body(cid) else {
            self.edit_error = Some("couldn't build a matching empty case".into());
            return false;
        };
        let name = self.templates[idx].0.clone();
        let mut after = info;
        after.branches.push(name);
        if after.labels.len() < after.branches.len() {
            after.labels.resize(after.branches.len(), String::new());
        }
        let before_n = self.composite_branches.get(&cid).map(|i| i.branches.len());
        self.apply_composite_edit(cid, after);
        // apply_composite_edit is a no-op on rebuild failure — confirm the case actually landed.
        self.composite_branches.get(&cid).map(|i| i.branches.len()) != before_n
    }

    /// Absorb a canvas node INTO a container: append it (type + config, disconnected) to the
    /// container's backing template and remove it from the outer graph — one compound undo. Its
    /// outer wires are dropped (rewire inside via the fullscreen editor). Composites and feedback
    /// ends are refused (they aren't plain serde nodes).
    pub(crate) fn absorb_into_container(&mut self, container: usize, node: usize) -> bool {
        if node == container
            || self.composite_branches.contains_key(&node)
            || self.graph.feedback_details(NodeId(node)).is_some()
        {
            return false;
        }
        let Some(info) = self.composite_branches.get(&container).cloned() else {
            return false;
        };
        let tab = self
            .branch_tab_of
            .get(&container)
            .copied()
            .unwrap_or(0)
            .min(info.branches.len().saturating_sub(1));
        let Some(tname) = info.branches.get(tab).cloned() else {
            return false;
        };
        let Some(before_spec) = self
            .templates
            .iter()
            .find(|(n, _)| *n == tname)
            .map(|(_, s)| s.clone())
        else {
            return false;
        };
        let Some((type_id, config)) = self
            .graph
            .node(NodeId(node))
            .map(|n| (n.node_type().to_string(), n.to_json()))
        else {
            return false;
        };
        // Refuse types the template factory can't rebuild (composites/reroute w/o registration
        // are fine; anything with a serde factory is fine — check by trying).
        if self.node_registry.build(&type_id, &config).is_none()
            && self.catalog.make(&type_id).is_none()
        {
            self.edit_error = Some(format!("can't absorb `{type_id}` (no factory)"));
            return false;
        }
        let mut after_spec = before_spec.clone();
        after_spec.nodes.push(octans_core::NodeSpec {
            type_id: type_id.clone(),
            config: config.clone(),
        });
        if octans_core::GroupTemplate::from_spec(
            &tname,
            after_spec.clone(),
            self.lowering_factories(),
            self.graph.registry(),
        )
        .is_err()
        {
            self.edit_error = Some("absorb failed: template no longer lowers".into());
            return false;
        }

        let edges: Vec<EdgeRec> = self
            .graph
            .edges()
            .filter(|e| e.from.0 == node || e.to.0 == node)
            .map(|e| {
                (
                    e.from.0,
                    e.from_port.to_string(),
                    e.to.0,
                    e.to_port.to_string(),
                )
            })
            .collect();
        let pos = self.manual_pos.get(&node).map(|p| (p.x, p.y));
        let compound = EditAction::Compound(vec![
            EditAction::TemplateEdit {
                name: tname.clone(),
                before: Some(before_spec),
                after: Some(after_spec),
            },
            EditAction::DeleteNode {
                id: node,
                type_id,
                config,
                edges,
                pos,
            },
        ]);
        self.apply_compound(compound);
        self.io_status = Some(format!("absorbed node into `{tname}` — wire it in ⛶"));
        true
    }

    /// Apply a compound edit forward and record it as one undo step.
    fn apply_compound(&mut self, action: EditAction) {
        self.apply_edit_public(&action, true);
        self.push_edit(action);
    }

    /// The composite section of the properties panel: kind, loop count, backing template(s) with
    /// add/remove/reorder, fullscreen/collapse.
    pub(crate) fn composite_properties_section(&mut self, ui: &mut egui::Ui, sel: NodeId) {
        let Some(info) = self.composite_branches.get(&sel.0).cloned() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.strong(format!(
                "{} {}",
                crate::containers::kind_icon(&info.kind),
                info.kind.replace('_', " ")
            ));
            if ui
                .button("↳ edit")
                .on_hover_text("enter this group/loop to edit its body (Tab)")
                .clicked()
            {
                self.enter_request = Some(sel.0);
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

        // Cases: each is its OWN inline body you enter to edit — no template to pick. N-ary
        // switches add/remove/reorder cases; a new case is a fresh, independent, empty body.
        let n_ary = matches!(info.kind.as_str(), "strategy" | "branch_switch");
        ui.label(egui::RichText::new("cases").small().strong());
        ui.small("↳ edit to go inside and add nodes — each case is independent");
        let live = self.live_branch(sel.0);
        let mut enter_case: Option<usize> = None;
        let mut add_case = false;
        // Case-tab rename: a per-frame buffer (persisted in `self.case_name_edit`) so the GLOBAL
        // template rename commits once on Enter / focus loss, not per keystroke.
        let mut case_edit = self.case_name_edit.take();
        let mut rename_request: Option<(usize, usize, String)> = None;
        for i in 0..info.branches.len() {
            ui.horizontal(|ui| {
                if live == Some(i) {
                    ui.colored_label(Color32::from_rgb(140, 200, 140), "●")
                        .on_hover_text("ran last tick");
                }
                // Selector value that picks this case (0,1,… or false/true for a bool switch).
                if let Some(sv) =
                    crate::canvas::branch_select_label(&info.kind, i, info.branches.len())
                {
                    ui.monospace(format!("{sv}:"));
                }
                // Editable name — this IS the case's body name (renamed globally on commit).
                let mut buf = match &case_edit {
                    Some(((c, j), b)) if *c == sel.0 && *j == i => b.clone(),
                    _ => info.label_for(i).to_string(),
                };
                let resp = ui
                    .add(
                        egui::TextEdit::singleline(&mut buf)
                            .desired_width(84.0)
                            .hint_text("name"),
                    )
                    .on_hover_text(
                        "the case's name — renames its body everywhere (Enter to commit)",
                    );
                if resp.gained_focus() || resp.changed() {
                    case_edit = Some(((sel.0, i), buf.clone()));
                }
                if resp.lost_focus() {
                    if let Some(((c, j), b)) = case_edit.take() {
                        if c == sel.0 && j == i {
                            rename_request = Some((c, j, b));
                        }
                    }
                }
                if ui
                    .small_button("↳ edit")
                    .on_hover_text("go inside this case and add nodes")
                    .clicked()
                {
                    enter_case = Some(i);
                }
                if n_ary {
                    if info.branches.len() > 1 && ui.small_button("✕").clicked() {
                        let mut a = info.clone();
                        a.branches.remove(i);
                        if i < a.labels.len() {
                            a.labels.remove(i);
                        }
                        after = Some(a);
                    }
                    if i > 0 && ui.small_button("⬆").clicked() {
                        let mut a = info.clone();
                        a.branches.swap(i - 1, i);
                        if i < a.labels.len() {
                            a.labels.swap(i - 1, i);
                        }
                        after = Some(a);
                    }
                }
            });
        }
        // Persist any in-progress tab rename; commit a finished one as a GLOBAL template rename.
        self.case_name_edit = case_edit;
        if let Some((cid, i, name)) = rename_request {
            self.rename_case(cid, i, &name);
        }
        if n_ary
            && ui
                .small_button("➕ add case")
                .on_hover_text("append a new, empty case (its own body)")
                .clicked()
        {
            add_case = true;
        }
        // A new case gets a fresh independent body whose boundary signature MATCHES the existing
        // cases (a typed passthrough of the switch's own ports) — so the switch rebuilds instead
        // of panicking on a signature mismatch. It's empty/editable; enter it to wire it up.
        if add_case {
            self.add_composite_case(sel.0);
        }
        if let Some(i) = enter_case {
            self.branch_tab_of.insert(sel.0, i);
            self.enter_request = Some(sel.0);
        }
        if let Some(a) = after {
            self.apply_composite_edit(sel.0, a);
        }

        // The INTERFACE editor: rename/add/remove the group's boundary inputs & outputs (only
        // meaningful when the selected branch's template exists).
        let tab = self
            .branch_tab_of
            .get(&sel.0)
            .copied()
            .unwrap_or(0)
            .min(info.branches.len().saturating_sub(1));
        if let Some(tname) = info.branches.get(tab).cloned() {
            self.interface_editor(ui, &tname);
        }
        ui.separator();
    }

    /// The group "interface" panel: rename / remove / add the zone's inputs & outputs. Ports are
    /// added INDIVIDUALLY (name + type), as ports on the body's Group Input / Output nodes — not
    /// by exposing some inner node's socket. Works the same for every container kind. Renames
    /// migrate the composite's graph edges (undoably).
    pub(crate) fn interface_editor(&mut self, ui: &mut egui::Ui, tname: &str) {
        let Some(spec) = self
            .templates
            .iter()
            .find(|(n, _)| n == tname)
            .map(|(_, s)| s.clone())
        else {
            return;
        };
        let gi = spec
            .nodes
            .iter()
            .position(|n| n.type_id == octans_core::GROUP_INPUT_TYPE);
        let go = spec
            .nodes
            .iter()
            .position(|n| n.type_id == octans_core::GROUP_OUTPUT_TYPE);
        ui.label(egui::RichText::new("interface").small().strong());

        // One `Op` on either side; applied to the gi/go node's ports, boundaries re-derived.
        enum Op {
            Rename(bool, String, String),
            Remove(bool, String),
            Add(bool, String, String),
            Retype(bool, String, String),
        }
        let mut op: Option<Op> = None;

        for (is_in, node_idx, arrow) in [(true, gi, "‹in "), (false, go, "out›")] {
            let Some(idx) = node_idx else { continue };
            let ports = spec_group_ports(&spec, idx);
            for (name, tyid) in &ports {
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            op = Some(Op::Remove(is_in, name.clone()));
                        }
                        // Editable port TYPE (was a static label).
                        let mut sel = tyid.clone();
                        egui::ComboBox::from_id_salt(("iface-retype", tname, is_in, name.as_str()))
                            .selected_text(tyid.rsplit('.').next().unwrap_or(tyid).to_string())
                            .width(66.0)
                            .show_ui(ui, |ui| {
                                for (label, tid) in crate::navigate::GROUP_IO_TYPES {
                                    ui.selectable_value(&mut sel, tid.to_string(), *label);
                                }
                            });
                        if sel != *tyid {
                            op = Some(Op::Retype(is_in, name.clone(), sel));
                        }
                        let mut nm = name.clone();
                        if ui
                            .add(
                                egui::TextEdit::singleline(&mut nm)
                                    .desired_width(ui.available_width().max(60.0)),
                            )
                            .changed()
                            && nm.trim() != name
                        {
                            op = Some(Op::Rename(is_in, name.clone(), nm));
                        }
                    });
                });
            }
            ui.horizontal(|ui| {
                ui.small(arrow);
                egui::ComboBox::from_id_salt(("iface-add", tname, is_in))
                    .selected_text(
                        self.new_port_type
                            .rsplit('.')
                            .next()
                            .unwrap_or(&self.new_port_type)
                            .to_string(),
                    )
                    .width(66.0)
                    .show_ui(ui, |ui| {
                        for (label, tid) in crate::navigate::GROUP_IO_TYPES {
                            ui.selectable_value(&mut self.new_port_type, tid.to_string(), *label);
                        }
                    });
                if ui.small_button("➕").clicked() {
                    let base = if is_in { "in" } else { "out" };
                    let taken = |n: &str| ports.iter().any(|(p, _)| p == n);
                    let name = if taken(base) {
                        (2..)
                            .map(|i| format!("{base}{i}"))
                            .find(|n| !taken(n))
                            .unwrap()
                    } else {
                        base.to_string()
                    };
                    op = Some(Op::Add(is_in, name, self.new_port_type.clone()));
                }
            });
        }

        // Apply the op to the chosen gi/go node's ports, re-derive boundaries, migrate renames.
        if let Some(op) = op {
            let mut s = spec.clone();
            let mut renames: Vec<(bool, String, String)> = Vec::new();
            let target = |is_in: bool| if is_in { gi } else { go };
            match op {
                Op::Add(is_in, name, elem) => {
                    if let Some(idx) = target(is_in) {
                        let mut ports = spec_group_ports(&s, idx);
                        ports.push((name, elem));
                        set_spec_group_ports(&mut s, idx, &ports);
                    }
                }
                Op::Remove(is_in, name) => {
                    if let Some(idx) = target(is_in) {
                        let mut ports = spec_group_ports(&s, idx);
                        ports.retain(|(p, _)| p != &name);
                        set_spec_group_ports(&mut s, idx, &ports);
                        // drop wires touching the removed port on the node's exposed side
                        s.edges.retain(|e| {
                            if is_in {
                                !(e.from == idx && e.from_port == name)
                            } else {
                                !(e.to == idx && e.to_port == name)
                            }
                        });
                    }
                }
                Op::Retype(is_in, name, elem) => {
                    if let Some(idx) = target(is_in) {
                        let mut ports = spec_group_ports(&s, idx);
                        for (p, t) in ports.iter_mut() {
                            if *p == name {
                                *t = elem.clone();
                            }
                        }
                        set_spec_group_ports(&mut s, idx, &ports);
                        // a type change invalidates the wires on this port's exposed side — drop
                        // them (the same way Remove does; the boundary type comes from the port).
                        s.edges.retain(|e| {
                            if is_in {
                                !(e.from == idx && e.from_port == name)
                            } else {
                                !(e.to == idx && e.to_port == name)
                            }
                        });
                    }
                }
                Op::Rename(is_in, old, new) => {
                    let new = new.trim().to_string();
                    if let Some(idx) = target(is_in) {
                        let mut ports = spec_group_ports(&s, idx);
                        if new.is_empty() || ports.iter().any(|(p, _)| p == &new) {
                            return;
                        }
                        for (p, _) in ports.iter_mut() {
                            if *p == old {
                                *p = new.clone();
                            }
                        }
                        set_spec_group_ports(&mut s, idx, &ports);
                        for e in s.edges.iter_mut() {
                            if is_in && e.from == idx && e.from_port == old {
                                e.from_port = new.clone();
                            }
                            if !is_in && e.to == idx && e.to_port == old {
                                e.to_port = new.clone();
                            }
                        }
                        renames.push((is_in, old, new));
                    }
                }
            }
            rederive_boundaries(&mut s, gi, go);
            self.apply_interface_edit(tname, s, renames);
        }
    }

    /// Apply an interface change to a template, undoably (migrating composite edges on rename).
    pub(crate) fn apply_interface_edit(
        &mut self,
        tname: &str,
        after: octans_core::BodySpec,
        renames: Vec<(bool, String, String)>,
    ) {
        if let Err(e) = octans_core::GroupTemplate::from_spec(
            tname,
            after.clone(),
            self.lowering_factories(),
            self.graph.registry(),
        ) {
            self.edit_error = Some(format!("interface edit failed: {e:?}"));
            return;
        }
        let Some(before) = self
            .templates
            .iter()
            .find(|(n, _)| n == tname)
            .map(|(_, s)| s.clone())
        else {
            return;
        };
        // Apply forward FIRST (so we can capture which parent edges a retype/removal orphans),
        // then record the edit with those dropped edges for undo.
        if let Some(slot) = self.templates.iter_mut().find(|(n, _)| n == tname) {
            slot.1 = after.clone();
        }
        self.rebuild_composites_using(tname);
        let ids: Vec<usize> = self
            .composite_branches
            .iter()
            .filter(|(_, i)| i.branches.iter().any(|b| b == tname))
            .map(|(id, _)| *id)
            .collect();
        for cid in &ids {
            for (is_input, old, new) in &renames {
                self.migrate_composite_edge(*cid, *is_input, old, new);
            }
        }
        // A retyped or removed boundary leaves its parent wires dangling — prune them, recording
        // each so undo can restore it (a rename is migrated above, never dropped here).
        let mut dropped_edges: Vec<crate::history::EdgeRec> = Vec::new();
        for cid in &ids {
            for (f, fp, t, tp) in self.graph.prune_orphan_edges(NodeId(*cid)) {
                dropped_edges.push((f.0, fp, t.0, tp));
            }
        }
        self.push_edit(EditAction::InterfaceEdit {
            name: tname.to_string(),
            before,
            after,
            renames,
            dropped_edges,
        });
        self.recompile();
        self.edit_error = None;
    }

    /// Rename the port on every graph edge touching composite `cid` from `old` to `new` (input
    /// side = edges INTO the node; output side = edges OUT of it).
    pub(crate) fn migrate_composite_edge(
        &mut self,
        cid: usize,
        is_input: bool,
        old: &str,
        new: &str,
    ) {
        let moves: Vec<(usize, String, usize, String)> = self
            .graph
            .edges()
            .filter(|e| {
                if is_input {
                    e.to.0 == cid && e.to_port == old
                } else {
                    e.from.0 == cid && e.from_port == old
                }
            })
            .map(|e| {
                (
                    e.from.0,
                    e.from_port.to_string(),
                    e.to.0,
                    e.to_port.to_string(),
                )
            })
            .collect();
        for (f, fp, t, tp) in moves {
            self.graph.remove_edge(NodeId(f), &fp, NodeId(t), &tp);
            let (nf, nfp, nt, ntp) = if is_input {
                (f, fp, t, new.to_string())
            } else {
                (f, new.to_string(), t, tp)
            };
            let _ = self.graph.connect(NodeId(nf), &nfp, NodeId(nt), &ntp);
        }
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
        let cur_depth = self.graph.feedback_depth(sel).unwrap_or(1);
        ui.strong("z⁻ⁿ feedback");
        ui.small(if cur_depth == 1 {
            "the reader emits what the writer received last tick".to_string()
        } else {
            format!("the reader emits what the writer received {cur_depth} ticks ago")
        });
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
        // z⁻ⁿ delay depth: how many ticks back the reader looks.
        let mut depth = cur_depth as u64;
        let mut new_depth: Option<usize> = None;
        ui.horizontal(|ui| {
            ui.label("delay (n)");
            if ui
                .add(egui::DragValue::new(&mut depth).range(1..=64))
                .on_hover_text("z⁻ⁿ: the reader yields the value written n ticks ago")
                .changed()
                && depth as usize != cur_depth
            {
                new_depth = Some(depth as usize);
            }
        });

        if new_elem.is_some() || new_initial.is_some() || new_depth.is_some() {
            let elem_after = new_elem.unwrap_or_else(|| elem_before.clone());
            let initial_after = match (&new_initial, &initial_json) {
                (Some(j), _) => Some(j.clone()),
                (None, Some(j)) if elem_after == elem_before => Some(j.clone()),
                _ => None,
            };
            let depth_after = new_depth.unwrap_or(cur_depth);
            self.apply_feedback_edit_n(reader, writer, &elem_after, initial_after, depth_after);
        }
        ui.separator();
    }

    /// Swap a feedback pair's element type / initial value in place (same node slots), pruning
    /// edges the new type invalidates, and setting the z⁻ⁿ delay depth. Undoable.
    pub(crate) fn apply_feedback_edit_n(
        &mut self,
        reader: NodeId,
        writer: NodeId,
        elem_after: &str,
        initial_after_json: Option<serde_json::Value>,
        depth_after: usize,
    ) {
        let Some((_, _, ty, initial)) = self.graph.feedback_details(reader) else {
            return;
        };
        let depth_before = self.graph.feedback_depth(reader).unwrap_or(1);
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
        let dropped = self.swap_feedback(reader, writer, elem_static, initial_val, depth_after);
        let after_json = initial_after_json.unwrap_or(serde_json::Value::Null);
        self.push_edit(EditAction::FeedbackEdit {
            reader: reader.0,
            writer: writer.0,
            elem_before,
            elem_after: elem_after.to_string(),
            initial_before: initial_before_json.unwrap_or(serde_json::Value::Null),
            initial_after: after_json,
            depth_before,
            depth_after,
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
        depth: usize,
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
            .restore_feedback(reader, writer, TypeSpec::scalar(elem), initial, depth);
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

    /// The feedback delay depth (z⁻ⁿ) is editable and undoable.
    #[test]
    fn feedback_depth_edit_and_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Blank);
        app.palette_elem = "octans.f64".into();
        app.add_feedback_ui();
        let (reader, writer, _) = app.graph.feedbacks().next().expect("a feedback pair");
        assert_eq!(app.graph.feedback_depth(reader), Some(1), "starts z⁻¹");
        app.apply_feedback_edit_n(reader, writer, "octans.f64", None, 3);
        assert_eq!(app.graph.feedback_depth(reader), Some(3), "delay set to 3");
        app.undo();
        assert_eq!(
            app.graph.feedback_depth(reader),
            Some(1),
            "undo restores z⁻¹"
        );
        app.redo();
        assert_eq!(app.graph.feedback_depth(reader), Some(3), "redo re-applies");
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
        app.apply_feedback_edit_n(
            reader,
            writer,
            "octans.f64",
            Some(serde_json::json!(10.0)),
            1,
        );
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

    /// A boolean switch places as a `bool_switch` composite with exactly two branches whose tabs
    /// read false/true; per-branch display labels round-trip through a CompositeInfo edit.
    #[test]
    fn bool_switch_has_two_false_true_branches_and_nameable_labels() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.add_blank_zone("bool_switch");
        let (id, info) = app
            .composite_branches
            .iter()
            .find(|(_, i)| i.kind == "bool_switch")
            .map(|(id, i)| (*id, i.clone()))
            .expect("bool switch placed");
        assert_eq!(info.branches.len(), 2, "false + true branches");
        assert_eq!(
            crate::canvas::branch_select_label("bool_switch", 0, 2).as_deref(),
            Some("false")
        );
        assert_eq!(
            crate::canvas::branch_select_label("bool_switch", 1, 2).as_deref(),
            Some("true")
        );
        // Name the true branch; the label survives a rebuild (undoable CompositeEdit).
        let mut after = info.clone();
        after.labels = vec!["off".into(), "on".into()];
        app.apply_composite_edit(id, after);
        let got = &app.composite_branches[&id];
        assert_eq!(got.label_for(0), "off");
        assert_eq!(got.label_for(1), "on");
        // Undo restores the un-labeled state.
        app.undo();
        assert_eq!(app.composite_branches[&id].label_for(0), info.branches[0]);
    }

    /// Every blank zone kind is instantiable from scratch (no template needed) — including Map,
    /// which is now placeable from the palette. (A fresh zone's input is unwired, so it only
    /// compiles once connected; here we just assert it places as a composite of its kind.)
    #[test]
    fn blank_zones_of_every_kind_are_instantiable() {
        for kind in [
            "group",
            "loop",
            "map",
            "branch_switch",
            "bool_switch",
            "strategy",
        ] {
            let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
            let before = app.graph.node_count();
            app.add_blank_zone(kind);
            assert!(
                app.composite_branches.values().any(|i| i.kind == kind),
                "{kind} zone was placed"
            );
            assert!(app.graph.node_count() > before, "{kind} added a node");
        }
    }

    /// A blank branch switch places with two INDEPENDENT private bodies (no shared template, none
    /// surfaced as a Group), and editing one case's body inline leaves the other untouched.
    #[test]
    fn blank_switch_cases_are_independent_private_bodies() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.add_blank_zone("branch_switch");
        let (id, info) = app
            .composite_branches
            .iter()
            .find(|(_, i)| i.kind == "branch_switch")
            .map(|(id, i)| (*id, i.clone()))
            .expect("branch switch placed");
        assert_eq!(info.branches.len(), 2);
        assert_ne!(
            info.branches[0], info.branches[1],
            "each case is its OWN body"
        );
        assert!(
            info.branches.iter().all(|b| app.private_bodies.contains(b)),
            "both cases are private zone bodies, not reusable Groups"
        );
        let (case0, case1) = (info.branches[0].clone(), info.branches[1].clone());
        let body_len = |app: &OctansApp, n: &str| {
            app.templates
                .iter()
                .find(|(t, _)| t == n)
                .unwrap()
                .1
                .nodes
                .len()
        };
        // Each seeded with just its Group Input + Group Output nodes (empty middle).
        assert_eq!(body_len(&app, &case0), 2, "gi + go only");
        assert_eq!(body_len(&app, &case1), 2);

        // Enter case 0, add a node, leave — case 0 grows, case 1 is untouched.
        app.branch_tab_of.insert(id, 0);
        app.enter_composite(id);
        app.add_node_from_catalog("octans.math.value")
            .expect("added a node inside case 0");
        app.pop_level();
        assert_eq!(
            body_len(&app, &case0),
            3,
            "case 0 gained the node (gi+go+value)"
        );
        assert_eq!(body_len(&app, &case1), 2, "case 1 stayed empty");
    }

    /// Adding a case to a switch whose cases are image→image (not the default f64) must build a
    /// signature-MATCHING empty body and rebuild — never panic on a boundary-signature mismatch.
    #[test]
    fn add_case_to_image_switch_matches_signature() {
        let mut app = OctansApp::from_scene(SceneKind::Branches);
        let id = *app
            .composite_branches
            .iter()
            .find(|(_, i)| i.kind == "branch_switch")
            .map(|(id, _)| id)
            .expect("switch");
        let sig = |app: &OctansApp, name: &str| -> (Vec<String>, Vec<String>) {
            let s = &app.templates.iter().find(|(t, _)| t == name).unwrap().1;
            (
                s.inputs.iter().map(|b| b.name.clone()).collect(),
                s.outputs.iter().map(|b| b.name.clone()).collect(),
            )
        };
        let ref_sig = sig(&app, "invert_t");

        // Mirror the "➕ add case" flow.
        let idx = app.matching_case_body(id).expect("matching body");
        let new_name = app.templates[idx].0.clone();
        let mut after = app.composite_branches[&id].clone();
        after.branches.push(new_name.clone());
        app.apply_composite_edit(id, after);

        assert!(
            app.edit_error.is_none(),
            "switch rebuilt cleanly: {:?}",
            app.edit_error
        );
        assert_eq!(app.composite_branches[&id].branches.len(), 3, "case added");
        assert_eq!(
            sig(&app, &new_name),
            ref_sig,
            "new case shares the switch's boundary signature"
        );
    }

    /// Scalar config params (a value node's `value`, a threshold's `thr`) are editable ON the
    /// node in the graph; the edit is an undoable ParamEdit.
    #[test]
    fn on_node_scalar_param_edits_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let n = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        let params = app.node_scalar_params(n.0);
        assert_eq!(params.len(), 1, "one on-node value field");
        assert_eq!(params[0].0, "value");
        app.set_param_field(n.0, "value", serde_json::json!(5.0));
        assert_eq!(
            app.node_scalar_params(n.0)[0].2.as_f64(),
            Some(5.0),
            "edited on the node"
        );
        app.undo();
        assert_eq!(
            app.node_scalar_params(n.0)[0].2.as_f64(),
            Some(1.0),
            "undo restores the value"
        );
    }

    /// A node whose input count depends on its config (Math's op arity) reshapes when the config
    /// changes, and any wire into a port that no longer exists is pruned.
    #[test]
    fn changing_arity_prunes_now_invalid_wires() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let v1 = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        let v2 = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 2.0 }))
            .unwrap();
        let m = app
            .add_node_with_config("octans.math.math", serde_json::json!({ "op": "add" }))
            .unwrap();
        assert!(app.try_connect(v1, "value", m, "a"));
        assert!(app.try_connect(v2, "value", m, "b"));
        // add (a,b) → floor (a only): the `b` wire must be pruned as the port disappears.
        app.set_param_field(m.0, "op", serde_json::json!("floor"));
        assert!(app.graph.has_edge(v1, "value", m, "a"), "`a` wire kept");
        assert!(
            !app.graph.has_edge(v2, "value", m, "b"),
            "`b` wire pruned (floor is unary)"
        );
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

#[cfg(test)]
mod review_regressions {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    /// [high] A graph that has ever had a node deleted must still save→load: the tombstone slot
    /// is serialized (positional NodeIds), so a factory for it must exist.
    #[test]
    fn deleted_node_survives_save_load() {
        let path = std::env::temp_dir().join("octans_tombstone_roundtrip.json");
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let n = app.graph.node_count();
        app.delete_node(NodeId(1)); // threshold
        assert_eq!(app.graph.node_count(), n, "tombstoned, not renumbered");
        app.graph_path = path.to_string_lossy().into_owned();
        app.save_graph();
        assert!(app.io_status.as_deref().unwrap_or("").starts_with("saved"));

        let mut app2 = OctansApp::from_scene(SceneKind::Tracker);
        app2.graph_path = app.graph_path.clone();
        app2.load_graph();
        let _ = std::fs::remove_file(&app.graph_path);
        assert!(
            app2.io_status
                .as_deref()
                .unwrap_or("")
                .starts_with("loaded"),
            "load must not fail on the tombstone: {:?}",
            app2.io_status
        );
        assert_eq!(app2.graph.node_count(), n);
    }

    /// [medium] Deleting a composite drops its composite_branches entry (else a later template
    /// edit replace_nodes the tombstoned slot back to life), and [medium] undo restores it.
    #[test]
    fn composite_delete_clears_bookkeeping_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap();
        assert!(app.composite_branches.contains_key(&fib.0));

        app.delete_node(fib);
        assert!(
            !app.composite_branches.contains_key(&fib.0),
            "composite bookkeeping dropped"
        );
        assert_eq!(
            app.graph.node(fib).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE
        );

        // a template edit must NOT resurrect the deleted node
        let spec = app
            .templates
            .iter()
            .find(|(n, _)| n == "fib")
            .map(|(_, s)| s.clone())
            .unwrap();
        app.set_template_undoable("fib", spec, false);
        assert_eq!(
            app.graph.node(fib).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "deleted composite stays dead"
        );

        // undo the template edit, then undo the delete → composite restored and ticks
        app.undo(); // template edit
        app.undo(); // delete
        assert!(app.composite_branches.contains_key(&fib.0), "delete undone");
        assert_eq!(app.graph.node(fib).unwrap().node_type(), "octans.core.loop");
        let t = app.engine.as_mut().unwrap().run_tick(&app.graph);
        assert_eq!(
            t.output(fib, "s").and_then(|v| v.downcast_ref::<f64>()),
            Some(&5.0),
            "restored loop computes again"
        );
    }
}

#[cfg(test)]
mod interface_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;

    /// Renaming a group's boundary renames the group node's port AND migrates the graph edge
    /// wired to it (so the wire doesn't orphan); undo restores the old name and the wire.
    #[test]
    fn rename_boundary_migrates_edges_and_undoes() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // a blank group: reroute body, boundary "value" in/out (f64)
        app.add_blank_zone("group");
        let grp = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.group")
            .map(|(id, _)| id)
            .unwrap();
        assert!(app
            .graph
            .node(grp)
            .unwrap()
            .inputs()
            .iter()
            .any(|p| p.name == "value"));

        // wire a source into the group's "value" input
        let src = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        assert!(app.try_connect(src, "value", grp, "value"));
        assert!(app.graph.has_edge(src, "value", grp, "value"));

        // rename boundary "value" → "x"
        let mut spec = app.templates.iter().last().map(|(_, s)| s.clone()).unwrap();
        let tname = app.templates.last().map(|(n, _)| n.clone()).unwrap();
        spec.inputs[0].name = "x".into();
        app.apply_interface_edit(&tname, spec, vec![(true, "value".into(), "x".into())]);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);

        // the group's port is now "x" and the wire followed it
        assert!(app
            .graph
            .node(grp)
            .unwrap()
            .inputs()
            .iter()
            .any(|p| p.name == "x"));
        assert!(
            app.graph.has_edge(src, "value", grp, "x"),
            "edge migrated to new port"
        );
        assert!(!app.graph.has_edge(src, "value", grp, "value"));

        app.undo();
        assert!(
            app.graph.has_edge(src, "value", grp, "value"),
            "undo restored the wire+name"
        );
    }

    /// Adding an interface output exposes an unexposed inner port; the group node grows a port.
    #[test]
    fn add_interface_output_exposes_inner_port() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.add_blank_zone("group");
        let grp = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.group")
            .map(|(id, _)| id)
            .unwrap();
        let tname = app.templates.last().map(|(n, _)| n.clone()).unwrap();
        // the reroute already exposes its only out; add another node to have an unexposed port
        let mut spec = app.templates.last().map(|(_, s)| s.clone()).unwrap();
        spec.nodes.push(octans_core::NodeSpec {
            type_id: "octans.math.value".into(),
            config: serde_json::json!({ "value": 7.0 }),
        });
        app.set_template_undoable(&tname, spec.clone(), false);
        // expose node #1's "value" output as a new boundary "value_2"
        let mut s2 = app
            .templates
            .iter()
            .find(|(n, _)| *n == tname)
            .map(|(_, s)| s.clone())
            .unwrap();
        s2.outputs.push(octans_core::BoundarySpec {
            name: "extra".into(),
            node: 1,
            port: "value".into(),
        });
        let out_before = app.graph.node(grp).unwrap().outputs().len();
        app.apply_interface_edit(&tname, s2, vec![]);
        assert!(app.edit_error.is_none(), "{:?}", app.edit_error);
        assert_eq!(app.graph.node(grp).unwrap().outputs().len(), out_before + 1);
        assert!(app
            .graph
            .node(grp)
            .unwrap()
            .outputs()
            .iter()
            .any(|p| p.name == "extra"));
    }

    /// Retyping a boundary port (inside the body) makes the parent's wire on that port incompatible,
    /// so it's dropped on exit — and undo must restore BOTH the old type and the dropped wire.
    #[test]
    fn retype_boundary_drops_outer_edge_then_undo_restores_it() {
        use octans_core::NodeId;
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.add_blank_zone("group");
        let grp = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.group")
            .map(|(id, _)| id)
            .unwrap();
        // wire an f64 source into the group's "value" input
        let src = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 1.0 }))
            .unwrap();
        assert!(app.try_connect(src, "value", grp, "value"));
        assert!(app.graph.has_edge(src, "value", grp, "value"));

        // go inside and retype the "value" input boundary f64 → i64
        app.enter_composite(grp.0);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        app.retype_group_port(gi.0, "value", "octans.i64");
        app.pop_level();

        // the group's "value" is now i64 and the incompatible outer wire was dropped
        assert!(
            app.graph
                .node(grp)
                .unwrap()
                .inputs()
                .iter()
                .any(|p| p.name == "value" && p.ty.id == "octans.i64"),
            "boundary retyped to i64: {:?}",
            app.graph
                .node(grp)
                .unwrap()
                .inputs()
                .iter()
                .map(|p| (p.name, p.ty.id))
                .collect::<Vec<_>>()
        );
        assert!(
            !app.graph.has_edge(src, "value", grp, "value"),
            "the now-incompatible outer wire was dropped"
        );

        // undo → f64 boundary back AND the wire restored (was previously non-undoable)
        app.undo();
        assert!(
            app.graph
                .node(grp)
                .unwrap()
                .inputs()
                .iter()
                .any(|p| p.name == "value" && p.ty.id == "octans.f64"),
            "undo restored the f64 boundary"
        );
        assert!(
            app.graph
                .has_edge(NodeId(src.0), "value", NodeId(grp.0), "value"),
            "undo restored the dropped outer wire"
        );
    }
}

#[cfg(test)]
mod absorb_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    /// Dropping a canvas node into a container absorbs it: the template grows by one node, the
    /// outer node is tombstoned, and one undo reverses BOTH (compound).
    #[test]
    fn absorb_node_into_container_is_one_undo() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.add_blank_zone("loop");
        let lp = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap();
        let tname = app.templates.last().map(|(n, _)| n.clone()).unwrap();
        let body_before = app
            .templates
            .iter()
            .find(|(n, _)| *n == tname)
            .map(|(_, s)| s.nodes.len())
            .unwrap();

        let extra = app
            .add_node_with_config("octans.math.value", serde_json::json!({ "value": 3.0 }))
            .unwrap();
        assert!(app.absorb_into_container(lp.0, extra.0));

        // template grew, outer node tombstoned
        let body_after = app
            .templates
            .iter()
            .find(|(n, _)| *n == tname)
            .map(|(_, s)| s.nodes.len())
            .unwrap();
        assert_eq!(body_after, body_before + 1, "template absorbed the node");
        assert_eq!(
            app.graph.node(extra).unwrap().node_type(),
            octans_core::TOMBSTONE_TYPE,
            "outer node removed"
        );

        app.undo();
        assert_eq!(
            app.templates
                .iter()
                .find(|(n, _)| *n == tname)
                .map(|(_, s)| s.nodes.len())
                .unwrap(),
            body_before,
            "template shrank back"
        );
        assert_eq!(
            app.graph.node(extra).unwrap().node_type(),
            "octans.math.value",
            "outer node restored — one compound undo did both"
        );
    }

    /// A composite can't be absorbed into another (not a plain serde node) — refused, no change.
    #[test]
    fn absorbing_a_composite_is_refused() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let loops: Vec<NodeId> = app
            .graph
            .nodes()
            .filter(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .collect();
        assert!(loops.len() >= 2);
        assert!(!app.absorb_into_container(loops[0].0, loops[1].0));
    }
}

#[cfg(test)]
mod move_tests {
    use crate::history::EditAction;
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use eframe::egui::pos2;

    /// A multi-node move is recorded as one Compound of MoveNodes; a single undo restores every
    /// node's prior position (the drag handler moves the whole selection together).
    #[test]
    fn compound_move_undoes_all_nodes_at_once() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // pretend two nodes were dragged from auto-layout to explicit spots
        app.manual_pos.insert(0, pos2(100.0, 100.0));
        app.manual_pos.insert(1, pos2(200.0, 120.0));
        app.push_edit(EditAction::Compound(vec![
            EditAction::MoveNode {
                id: 0,
                before: None,
                after: (100.0, 100.0),
            },
            EditAction::MoveNode {
                id: 1,
                before: None,
                after: (200.0, 120.0),
            },
        ]));

        app.undo();
        assert!(!app.manual_pos.contains_key(&0), "node 0 move undone");
        assert!(
            !app.manual_pos.contains_key(&1),
            "node 1 move undone in the same step"
        );

        app.redo();
        assert_eq!(
            app.manual_pos.get(&0).map(|p| (p.x, p.y)),
            Some((100.0, 100.0))
        );
        assert_eq!(
            app.manual_pos.get(&1).map(|p| (p.x, p.y)),
            Some((200.0, 120.0))
        );
    }
}

#[cfg(test)]
mod mute_tests {
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::NodeId;

    /// M-toggle mutes the selection (undoable) and it survives save→load.
    #[test]
    fn toggle_mute_is_undoable_and_persists() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let thr = NodeId(1);
        app.selected = Some(thr);
        app.toggle_mute_selected();
        assert!(app.graph.is_muted(thr), "muted");
        app.undo();
        assert!(!app.graph.is_muted(thr), "unmuted by undo");
        app.redo();
        assert!(app.graph.is_muted(thr), "re-muted by redo");

        // persistence
        let path = std::env::temp_dir().join("octans_mute_roundtrip.json");
        app.graph_path = path.to_string_lossy().into_owned();
        app.save_graph();
        let mut app2 = OctansApp::from_scene(SceneKind::Tracker);
        app2.graph_path = app.graph_path.clone();
        app2.load_graph();
        let _ = std::fs::remove_file(&app.graph_path);
        assert!(app2.graph.is_muted(thr), "mute survived save/load");
    }

    /// Muting the whole selection flips each node.
    #[test]
    fn mute_applies_to_multi_selection() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        app.sel_set.insert(1);
        app.sel_set.insert(2);
        app.toggle_mute_selected();
        assert!(app.graph.is_muted(NodeId(1)) && app.graph.is_muted(NodeId(2)));
        app.undo();
        assert!(
            !app.graph.is_muted(NodeId(1)) && !app.graph.is_muted(NodeId(2)),
            "one undo unmutes both"
        );
    }
}

#[cfg(test)]
mod interaction_tests {
    use crate::scene::SceneKind;
    use crate::{OctansApp, PendingWire};
    use octans_core::NodeId;

    /// Link-drag-search: with a pending wire from the camera's `frame` output, creating a
    /// Threshold auto-wires cam.frame → threshold.image (first compatible input).
    #[test]
    fn link_drag_from_output_autowires_new_node() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let cam = NodeId(0);
        let ty = app.port_type(cam, "frame", false).unwrap();
        app.pending_wire = Some(PendingWire::FromOutput(cam, "frame".into(), ty));
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        app.auto_connect_pending(thr);
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "cam.frame auto-wired into the new threshold's image input"
        );
        assert!(app.pending_wire.is_none(), "pending consumed");
    }

    /// Input-side link-drag: pending ToInput on a threshold's `image` finds a new source node's
    /// compatible output and wires it in.
    #[test]
    fn link_drag_from_input_autowires_source() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        // add a fresh threshold with an unconnected image input
        let thr = app.add_node_from_catalog("octans.std.threshold").unwrap();
        let ty = app.port_type(thr, "image", true).unwrap();
        app.pending_wire = Some(PendingWire::ToInput(thr, "image".into(), ty));
        let cam = app
            .add_node_from_catalog("octans.std.synthetic_camera")
            .unwrap();
        app.auto_connect_pending(cam);
        assert!(
            app.graph.has_edge(cam, "frame", thr, "image"),
            "new camera's frame auto-wired into the threshold"
        );
    }
}
