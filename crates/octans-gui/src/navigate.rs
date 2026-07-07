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

/// Types offered in the Group I/O "add port" dropdown: `(label, type-id)`.
pub(crate) const GROUP_IO_TYPES: &[(&str, &str)] = &[
    ("float", "octans.f64"),
    ("int", "octans.u32"),
    ("byte", "octans.u8"),
    ("bool", "octans.bool"),
    ("image", "octans.std.image"),
    ("pixel", "octans.track.px"),
    ("point3", "octans.track.pt3"),
    ("proj", "octans.track.proj"),
];

/// One saved editing level (the parent document while you edit a child body).
pub(crate) struct EditLevel {
    /// The template this level's child body writes back into.
    pub(crate) template_name: String,
    /// The parent composite node id we descended from (its ports = the body's Group I/O ports).
    pub(crate) composite_id: usize,
    /// Boundary renames made inside this body (a Group I/O port renamed), to migrate the parent
    /// composite's wires on exit.
    pub(crate) renames: Vec<(bool, String, String)>,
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
            portals: spec.portals.clone(),
        };
        // Composite-aware factories so a body may itself contain composites (nested loops/groups).
        // Their configs carry `{branches, count}`; the branch templates live in the global set.
        // catch_unwind: a missing/incompatible nested template must surface, not crash.
        let facs = self.lowering_factories();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            gspec.build(Self::body_registry(), &facs).ok()
        }))
        .ok()
        .flatten()
    }

    /// Reconstruct the composite metadata (`composite_branches`) for a body's composite nodes from
    /// their `{branches, count}` configs — so, once inside the body, a nested composite renders as
    /// a container and can be entered. Keyed by the child graph's node index (== spec node index).
    fn composite_branches_from_spec(&self, spec: &BodySpec) -> HashMap<usize, CompositeInfo> {
        let mut m = HashMap::new();
        for (i, n) in spec.nodes.iter().enumerate() {
            let kind = match n.type_id.as_str() {
                "octans.core.loop" => "loop",
                "octans.core.map" => "map",
                "octans.core.sim" => "sim",
                "octans.core.group" => "group",
                "octans.core.branch_switch" => "branch_switch",
                "octans.core.bool_switch" => "bool_switch",
                "octans.core.strategy" => "strategy",
                _ => continue,
            };
            let branches: Vec<String> =
                serde_json::from_value(n.config.get("branches").cloned().unwrap_or_default())
                    .unwrap_or_default();
            if branches.is_empty() {
                continue;
            }
            let count = n.config.get("count").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            m.insert(
                i,
                CompositeInfo {
                    kind: kind.to_string(),
                    branches,
                    count,
                    labels: Vec::new(),
                },
            );
        }
        m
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
        // The breadcrumb shows the case's tab LABEL when set (the branch template is an internal
        // `·zoneN`); `name` stays the template key used to rebuild on exit.
        let crumb = format!(
            "{} {}",
            crate::containers::kind_icon(&info.kind),
            info.label_for(tab)
        );

        // Swap the parent document out into a saved level; install the child document.
        let level = EditLevel {
            template_name: name,
            composite_id: id,
            renames: Vec::new(),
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
        // Reconstruct the child body's composite metadata so nested composites render + open.
        self.composite_branches = self.composite_branches_from_spec(&spec);
        self.body_cache.clear();
        self.containers.clear();
        self.reset_nav_transient();
        self.rebuild_after_edit();
        // Pin the body's laid-out positions (same as at startup) so edits INSIDE the group — e.g.
        // disconnecting a wire — don't re-flow the body nodes ("another tidy on disconnect").
        self.pin_positions();
        self.fit_view();
    }

    /// Capture the current (child) graph back into a `BodySpec`, re-indexing around tombstones.
    /// The boundary contract is DERIVED from the body's Group Input / Group Output nodes (their
    /// ports ARE the interface), so adding/removing/renaming their ports propagates on exit.
    fn graph_to_body(&self) -> BodySpec {
        use octans_core::{GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
        let mut remap: HashMap<usize, usize> = HashMap::new();
        let mut nodes: Vec<NodeSpec> = Vec::new();
        for (id, node) in self.graph.nodes() {
            if node.node_type() == TOMBSTONE_TYPE {
                continue;
            }
            remap.insert(id.0, nodes.len());
            // A composite node's `to_json` is null — bake in what rebuilds it (its branch template
            // names + loop count), so a nested composite survives capture instead of vanishing.
            let config = match self.composite_branches.get(&id.0) {
                Some(info) => serde_json::json!({
                    "branches": info.branches,
                    "count": info.count,
                }),
                None => node.to_json(),
            };
            nodes.push(NodeSpec {
                type_id: node.node_type().to_string(),
                config,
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
        // Derive the boundary contract from the Group Input / Group Output nodes' ports.
        let mut inputs: Vec<BoundarySpec> = Vec::new();
        let mut outputs: Vec<BoundarySpec> = Vec::new();
        for (id, node) in self.graph.nodes() {
            let Some(&local) = remap.get(&id.0) else {
                continue;
            };
            let target = match node.node_type() {
                GROUP_INPUT_TYPE => &mut inputs,
                GROUP_OUTPUT_TYPE => &mut outputs,
                _ => continue,
            };
            for p in node.outputs() {
                target.push(BoundarySpec {
                    name: p.name.to_string(),
                    node: local,
                    port: p.name.to_string(),
                });
            }
        }
        // Feedback (z⁻¹) portals inside the body, with reader/writer indices remapped to local
        // (compacted) node indices. Without this, a portal placed in the body is lost on capture —
        // its reader/writer have no factory, so the body wipes on the next rebuild.
        let portals: Vec<octans_core::PortalSpec> = self
            .graph
            .feedback_specs()
            .into_iter()
            .filter_map(|ps| {
                Some(octans_core::PortalSpec {
                    reader: *remap.get(&ps.reader)?,
                    writer: *remap.get(&ps.writer)?,
                    elem: ps.elem,
                    initial: ps.initial,
                    depth: ps.depth,
                })
            })
            .collect();
        BodySpec {
            nodes,
            edges,
            inputs,
            outputs,
            defaults,
            portals,
        }
    }

    /// Exit one level (Tab out / breadcrumb): write the edited body back into its template
    /// (undoably, rebuilding every composite using it), then restore the parent document.
    pub(crate) fn pop_level(&mut self) {
        let Some(level) = self.edit_stack.pop() else {
            return;
        };
        let spec = self.graph_to_body();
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

        // Write the edited body back, but only if it actually changed — a no-op enter→exit must
        // not touch undo/redo history. `apply_interface_edit` rebuilds every composite using the
        // template, migrates the parent's wires across boundary RENAMES, and prunes (undoably) the
        // wires a RETYPE or REMOVAL orphans — recording it all as one InterfaceEdit. For a
        // brand-new template (no `before`) there are no parent wires yet, so just register it.
        match self.templates.iter().find(|(n, _)| *n == name) {
            Some((_, cur)) => {
                let unchanged = serde_json::to_value(cur).ok() == serde_json::to_value(&spec).ok();
                if !unchanged {
                    self.apply_interface_edit(&name, spec, level.renames.clone());
                }
            }
            None => self.templates.push((name, spec)),
        }
        self.rebuild_after_edit();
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
        self.wire_menu = None;
        self.case_name_edit = None;
        self.values.clear();
        self.history.clear();
        self.textures.clear();
        self.last_tick = None;
        self.tick_count = 0;
        self.run = crate::RunState::Stopped;
        self.accumulator = 0.0;
        self.tune_results.clear();
        self.tune_run = None;
    }

    /// A Group I/O node's ports as `(name, type-id)`.
    fn group_io_ports(&self, node_id: usize) -> Vec<(String, String)> {
        self.graph
            .node(NodeId(node_id))
            .map(|n| {
                n.outputs()
                    .iter()
                    .map(|p| (p.name.to_string(), p.ty.id.to_string()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Rebuild a Group I/O node with a new port set, refresh the view/layout, recompile. (Not a
    /// discrete undo step — the whole body edit is captured as one TemplateEdit on exit.)
    fn set_group_io_ports(&mut self, node_id: usize, ports: &[(String, String)]) {
        let Some(node) = self.graph.node(NodeId(node_id)) else {
            return;
        };
        let type_id = node.node_type().to_string();
        let cfg = serde_json::json!({
            "ports": ports.iter()
                .map(|(n, e)| serde_json::json!({ "name": n, "elem": e }))
                .collect::<Vec<_>>()
        });
        if let Some(nn) = self.node_registry.build(&type_id, &cfg) {
            self.graph.replace_node(NodeId(node_id), nn);
            self.view = crate::model::ViewGraph::from_graph(&self.graph);
            self.relayout();
            self.recompile();
        }
    }

    /// If we're editing inside a LOOP or SIM body, the OTHER Group I/O node. Their inputs and
    /// outputs must stay in lockstep — each output feeds back into its paired input, so the port
    /// sets (names + types) must match, or `Loop`/`SimZone::from_body` panics and the rebuild
    /// silently reverts. `None` for groups/switches (independent interfaces).
    fn loop_io_sibling(&self, node_id: usize) -> Option<usize> {
        use octans_core::{GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
        let lvl = self.edit_stack.last()?;
        if !matches!(
            lvl.composite_branches.get(&lvl.composite_id)?.kind.as_str(),
            "loop" | "sim"
        ) {
            return None;
        }
        let want = match self.graph.node(NodeId(node_id))?.node_type() {
            GROUP_INPUT_TYPE => GROUP_OUTPUT_TYPE,
            GROUP_OUTPUT_TYPE => GROUP_INPUT_TYPE,
            _ => return None,
        };
        self.graph
            .nodes()
            .find(|(_, n)| n.node_type() == want)
            .map(|(id, _)| id.0)
    }

    /// Keep a loop's sibling Group I/O in lockstep with `node_id`'s ports (names + types),
    /// dropping the sibling's now-invalid exposed-side wires (a port that was removed or retyped).
    fn mirror_loop_io(&mut self, node_id: usize) {
        use octans_core::{GROUP_INPUT_TYPE, LOOP_INDEX_PORT};
        let Some(sib) = self.loop_io_sibling(node_id) else {
            return;
        };
        let sib_is_in =
            self.graph.node(NodeId(sib)).map(|n| n.node_type()) == Some(GROUP_INPUT_TYPE);
        // Only the LOOP-THROUGH ports are kept in lockstep — the implicit `index` input (Blender's
        // Repeat "Iteration" socket) lives on the input side alone and is never mirrored across.
        let through: Vec<(String, String)> = self
            .group_io_ports(node_id)
            .into_iter()
            .filter(|(n, _)| n != LOOP_INDEX_PORT)
            .collect();
        // Preserve the sibling's own `index` port (present only when the sibling IS the input side).
        let sib_index: Vec<(String, String)> = self
            .group_io_ports(sib)
            .into_iter()
            .filter(|(n, _)| n == LOOP_INDEX_PORT)
            .collect();
        let mut want = through;
        if sib_is_in {
            want.extend(sib_index);
        }
        let have = self.group_io_ports(sib);
        if want == have {
            return;
        }
        // Sibling ports whose type changed or that vanished → their wires are invalid.
        let invalid: Vec<String> = have
            .iter()
            .filter(|(n, t)| {
                want.iter()
                    .find(|(wn, _)| wn == n)
                    .map(|(_, wt)| wt != t)
                    .unwrap_or(true)
            })
            .map(|(n, _)| n.clone())
            .collect();
        self.set_group_io_ports(sib, &want);
        for name in invalid {
            let victims: Vec<(usize, String, usize, String)> = if sib_is_in {
                self.graph
                    .edges()
                    .filter(|e| e.from.0 == sib && e.from_port == name)
                    .map(|e| {
                        (
                            e.from.0,
                            e.from_port.to_string(),
                            e.to.0,
                            e.to_port.to_string(),
                        )
                    })
                    .collect()
            } else {
                self.graph
                    .edges()
                    .filter(|e| e.to.0 == sib && e.to_port == name)
                    .map(|e| {
                        (
                            e.from.0,
                            e.from_port.to_string(),
                            e.to.0,
                            e.to_port.to_string(),
                        )
                    })
                    .collect()
            };
            for (f, fp, t, tp) in victims {
                self.graph.remove_edge(NodeId(f), &fp, NodeId(t), &tp);
            }
        }
        let _ = self.graph.prune_orphan_edges(NodeId(sib));
        self.recompile();
    }

    /// Reorder a Group I/O port up/down (Blender lets you reorder sockets). Reorders the composite
    /// node's ports to match; a no-op at the ends.
    pub(crate) fn move_group_port(&mut self, node_id: usize, name: &str, up: bool) {
        let mut ports = self.group_io_ports(node_id);
        let Some(i) = ports.iter().position(|(n, _)| n == name) else {
            return;
        };
        let j = if up {
            i.checked_sub(1)
        } else {
            (i + 1 < ports.len()).then_some(i + 1)
        };
        let Some(j) = j else { return };
        ports.swap(i, j);
        self.set_group_io_ports(node_id, &ports);
        self.mirror_loop_io(node_id);
        self.recompile();
    }

    /// Add a port to a Group I/O node (a new zone input/output). No-op on empty / duplicate name.
    /// A port name that doesn't collide with `node_id`'s existing Group I/O ports: `base`, else
    /// `base.001`, `base.002`… (Blender's duplicate-suffix style). Empty `base` becomes `value`.
    fn unique_group_port(&self, node_id: usize, base: &str) -> String {
        let existing = self.group_io_ports(node_id);
        let taken = |s: &str| existing.iter().any(|(n, _)| n == s);
        let base = if base.trim().is_empty() {
            "value"
        } else {
            base
        };
        if !taken(base) {
            return base.to_string();
        }
        (1..)
            .map(|i| format!("{base}.{i:03}"))
            .find(|c| !taken(c))
            .unwrap()
    }

    /// Complete a wire dropped on a Group I/O node's grey virtual socket: materialise a fresh port
    /// (named after the OTHER endpoint, typed to match it), then wire it — Blender's "connect to
    /// the empty socket to grow the interface". Returns whether a port was created.
    pub(crate) fn connect_via_virtual(
        &mut self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> bool {
        if from_port == crate::canvas::VIRTUAL_PORT {
            // Group Input's virtual OUTPUT → an inner input: new group input typed like the target.
            let Some(ty) = self.port_type(to, to_port, true) else {
                return false;
            };
            let name = self.unique_group_port(from.0, to_port);
            self.add_group_port(from.0, &name, ty.id);
            self.try_connect(from, &name, to, to_port);
            true
        } else if to_port == crate::canvas::VIRTUAL_PORT {
            // An inner output → Group Output's virtual INPUT: new group output typed like the source.
            let Some(ty) = self.port_type(from, from_port, false) else {
                return false;
            };
            let name = self.unique_group_port(to.0, from_port);
            self.add_group_port(to.0, &name, ty.id);
            self.try_connect(from, from_port, to, &name);
            true
        } else {
            false
        }
    }

    pub(crate) fn add_group_port(&mut self, node_id: usize, name: &str, type_id: &str) {
        let name = name.trim();
        let mut ports = self.group_io_ports(node_id);
        if name.is_empty() || ports.iter().any(|(n, _)| n == name) {
            return;
        }
        ports.push((name.to_string(), type_id.to_string()));
        self.set_group_io_ports(node_id, &ports);
        self.mirror_loop_io(node_id);
    }

    /// Remove a port from a Group I/O node, pruning any wires that referenced it.
    pub(crate) fn remove_group_port(&mut self, node_id: usize, name: &str) {
        let mut ports = self.group_io_ports(node_id);
        ports.retain(|(n, _)| n != name);
        self.set_group_io_ports(node_id, &ports);
        let _ = self.graph.prune_orphan_edges(NodeId(node_id));
        self.mirror_loop_io(node_id);
        self.recompile();
    }

    /// Rename a Group I/O port: rebuild the node with the new name, move any wires on its exposed
    /// side onto the new port, and record the rename so the parent composite's wires migrate on
    /// exit. No-op on empty / duplicate name.
    pub(crate) fn rename_group_port(&mut self, node_id: usize, old: &str, new: &str) {
        use octans_core::GROUP_INPUT_TYPE;
        let new = new.trim();
        let mut ports = self.group_io_ports(node_id);
        if new.is_empty()
            || !ports.iter().any(|(n, _)| n == old)
            || ports.iter().any(|(n, _)| n == new)
        {
            return;
        }
        let is_in =
            self.graph.node(NodeId(node_id)).map(|n| n.node_type()) == Some(GROUP_INPUT_TYPE);
        // Wires on the exposed side that must follow the rename.
        let rewire: Vec<(usize, String)> = if is_in {
            self.graph
                .edges()
                .filter(|e| e.from.0 == node_id && e.from_port == old)
                .map(|e| (e.to.0, e.to_port.to_string()))
                .collect()
        } else {
            self.graph
                .edges()
                .filter(|e| e.to.0 == node_id && e.to_port == old)
                .map(|e| (e.from.0, e.from_port.to_string()))
                .collect()
        };
        for (other, oport) in &rewire {
            if is_in {
                self.graph
                    .remove_edge(NodeId(node_id), old, NodeId(*other), oport);
            } else {
                self.graph
                    .remove_edge(NodeId(*other), oport, NodeId(node_id), old);
            }
        }
        for (n, _) in ports.iter_mut() {
            if n == old {
                *n = new.to_string();
            }
        }
        self.set_group_io_ports(node_id, &ports);
        for (other, oport) in &rewire {
            let _ = if is_in {
                self.graph
                    .connect(NodeId(node_id), new, NodeId(*other), oport)
            } else {
                self.graph
                    .connect(NodeId(*other), oport, NodeId(node_id), new)
            };
        }
        if let Some(level) = self.edit_stack.last_mut() {
            level
                .renames
                .push((is_in, old.to_string(), new.to_string()));
        }
        self.mirror_loop_io(node_id);
        self.recompile();
    }

    /// Change the TYPE of an existing Group I/O port: rebuild the node with the new element type
    /// and drop the wires on its exposed side (a type change makes them invalid — the boundary
    /// type is derived from the port). Captured in the body's TemplateEdit on exit, which rebuilds
    /// composites using the group (matching the rename/remove behaviour). No-op if unchanged.
    pub(crate) fn retype_group_port(&mut self, node_id: usize, name: &str, new_elem: &str) {
        use octans_core::GROUP_INPUT_TYPE;
        let mut ports = self.group_io_ports(node_id);
        let Some(slot) = ports.iter_mut().find(|(n, _)| n == name) else {
            return;
        };
        if slot.1 == new_elem {
            return;
        }
        slot.1 = new_elem.to_string();
        let is_in =
            self.graph.node(NodeId(node_id)).map(|n| n.node_type()) == Some(GROUP_INPUT_TYPE);
        // Wires on the exposed side of this port become type-invalid; collect then drop them.
        let victims: Vec<(usize, String, usize, String)> = if is_in {
            self.graph
                .edges()
                .filter(|e| e.from.0 == node_id && e.from_port == name)
                .map(|e| {
                    (
                        e.from.0,
                        e.from_port.to_string(),
                        e.to.0,
                        e.to_port.to_string(),
                    )
                })
                .collect()
        } else {
            self.graph
                .edges()
                .filter(|e| e.to.0 == node_id && e.to_port == name)
                .map(|e| {
                    (
                        e.from.0,
                        e.from_port.to_string(),
                        e.to.0,
                        e.to_port.to_string(),
                    )
                })
                .collect()
        };
        self.set_group_io_ports(node_id, &ports);
        for (f, fp, t, tp) in victims {
            self.graph.remove_edge(NodeId(f), &fp, NodeId(t), &tp);
        }
        self.mirror_loop_io(node_id);
        self.recompile();
    }

    /// The port editor shown when a Group Input / Output node is selected inside a body: rename /
    /// remove existing ports, and add a new one with a type picked from a dropdown. Rows lay the
    /// name field out to fill the panel (buttons pinned right) so it can't be squeezed off-screen.
    pub(crate) fn group_io_port_editor(&mut self, ui: &mut egui::Ui, node_id: usize) {
        use octans_core::{GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
        let Some(kind) = self.graph.node(NodeId(node_id)).map(|n| n.node_type()) else {
            return;
        };
        let is_in = match kind {
            GROUP_INPUT_TYPE => true,
            GROUP_OUTPUT_TYPE => false,
            _ => return,
        };
        ui.heading(if is_in {
            "⇥ Group Input"
        } else {
            "Group Output ⇥"
        });
        ui.small("this zone's interface — rename / remove ports, or add one below, then wire them");
        let ports = self.group_io_ports(node_id);
        enum Op {
            Rename(String, String),
            Remove(String),
            Add(String, String),
            Retype(String, String),
            Move(String, bool),
        }
        let mut op: Option<Op> = None;
        for (name, tyid) in &ports {
            ui.horizontal(|ui| {
                // Buttons pinned to the right; the name field fills the remaining width.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("✕").on_hover_text("remove port").clicked() {
                        op = Some(Op::Remove(name.clone()));
                    }
                    if ui.small_button("▼").on_hover_text("move down").clicked() {
                        op = Some(Op::Move(name.clone(), false));
                    }
                    if ui.small_button("▲").on_hover_text("move up").clicked() {
                        op = Some(Op::Move(name.clone(), true));
                    }
                    // Editable port TYPE (was a static label).
                    let mut sel = tyid.clone();
                    egui::ComboBox::from_id_salt(("gio-retype", node_id, name.as_str()))
                        .selected_text(tyid.rsplit('.').next().unwrap_or(tyid).to_string())
                        .width(66.0)
                        .show_ui(ui, |ui| {
                            for (label, tid) in GROUP_IO_TYPES {
                                ui.selectable_value(&mut sel, tid.to_string(), *label);
                            }
                        });
                    if sel != *tyid {
                        op = Some(Op::Retype(name.clone(), sel));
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
                        op = Some(Op::Rename(name.clone(), nm));
                    }
                });
            });
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("＋");
            egui::ComboBox::from_id_salt(("gio-type", node_id))
                .selected_text(
                    self.new_port_type
                        .rsplit('.')
                        .next()
                        .unwrap_or(&self.new_port_type)
                        .to_string(),
                )
                .show_ui(ui, |ui| {
                    for (label, tid) in GROUP_IO_TYPES {
                        ui.selectable_value(&mut self.new_port_type, tid.to_string(), *label);
                    }
                });
            let add = ui.small_button("add").clicked();
            let nm = self.new_port_name.clone();
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.new_port_name)
                    .hint_text("port name (optional)")
                    .desired_width(ui.available_width().max(60.0)),
            );
            let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if add || enter {
                // Auto-name if blank so "add" always does something (in / in2 / …, out / …).
                let name = if nm.trim().is_empty() {
                    let base = if is_in { "in" } else { "out" };
                    let taken = |n: &str| ports.iter().any(|(p, _)| p == n);
                    if taken(base) {
                        (2..)
                            .map(|i| format!("{base}{i}"))
                            .find(|n| !taken(n))
                            .unwrap()
                    } else {
                        base.to_string()
                    }
                } else {
                    nm.trim().to_string()
                };
                op = Some(Op::Add(name, self.new_port_type.clone()));
            }
        });
        // Inside a LOOP body, the Group Input can expose the implicit iteration counter with one
        // click (Blender's Repeat "Iteration" socket) — no separate LoopIndex node needed. It's
        // injected each pass and, unlike loop-through ports, is never mirrored to the output side.
        let in_loop_body = self
            .edit_stack
            .last()
            .and_then(|l| l.composite_branches.get(&l.composite_id))
            .map(|i| i.kind == "loop")
            .unwrap_or(false);
        if is_in
            && in_loop_body
            && !ports.iter().any(|(n, _)| n == octans_core::LOOP_INDEX_PORT)
            && ui
                .button("＋ loop index")
                .on_hover_text("expose the current iteration (0-based) to the body")
                .clicked()
        {
            op = Some(Op::Add(
                octans_core::LOOP_INDEX_PORT.to_string(),
                "octans.f64".to_string(),
            ));
        }
        match op {
            Some(Op::Rename(old, new)) => self.rename_group_port(node_id, &old, &new),
            Some(Op::Remove(name)) => self.remove_group_port(node_id, &name),
            Some(Op::Add(name, ty)) => {
                self.add_group_port(node_id, &name, &ty);
                self.new_port_name.clear();
            }
            Some(Op::Retype(name, ty)) => self.retype_group_port(node_id, &name, &ty),
            Some(Op::Move(name, up)) => self.move_group_port(node_id, &name, up),
            None => {}
        }
    }

    /// The breadcrumb bar (root ▸ group ▸ …). Clicking a segment climbs out to it.
    pub(crate) fn breadcrumb_ui(&mut self, ui: &mut egui::Ui) {
        if self.edit_stack.is_empty() {
            return;
        }
        // If we're inside a multi-case switch/strategy body, offer case tabs right in the
        // breadcrumb so you can hop between cases without popping out and re-entering by hand.
        let case_tabs: Option<(usize, Vec<String>, usize)> = self.edit_stack.last().and_then(|l| {
            let info = l.composite_branches.get(&l.composite_id)?;
            if !matches!(
                info.kind.as_str(),
                "branch_switch" | "bool_switch" | "strategy"
            ) || info.branches.len() <= 1
            {
                return None;
            }
            let current = info
                .branches
                .iter()
                .position(|b| *b == l.template_name)
                .unwrap_or(0);
            let labels = (0..info.branches.len())
                .map(|i| {
                    let name = info.label_for(i);
                    match crate::canvas::branch_select_label(&info.kind, i, info.branches.len()) {
                        Some(sel) if name.is_empty() => sel,
                        Some(sel) => format!("{sel}: {name}"),
                        None if name.is_empty() => format!("case {i}"),
                        None => name.to_string(),
                    }
                })
                .collect();
            Some((l.composite_id, labels, current))
        });

        let mut jump: Option<usize> = None;
        let mut switch_case: Option<(usize, usize)> = None;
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
            // Case tabs for the switch body we're inside (edit a sibling case in one click).
            if let Some((cid, labels, current)) = &case_tabs {
                ui.separator();
                ui.weak("case:");
                for (i, label) in labels.iter().enumerate() {
                    if ui.selectable_label(i == *current, label).clicked() && i != *current {
                        switch_case = Some((*cid, i));
                    }
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.weak("editing a group body — Tab or click a crumb to exit");
            });
        });
        if let Some((cid, i)) = switch_case {
            // Write back the current case, then re-enter the chosen sibling case at the same depth.
            self.pop_level();
            self.branch_tab_of.insert(cid, i);
            self.enter_composite(cid);
        } else if let Some(depth) = jump {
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
    use octans_core::NodeId;

    fn fib_loop(app: &OctansApp) -> NodeId {
        app.graph
            .nodes()
            .find(|(_, n)| n.node_type() == "octans.core.loop")
            .map(|(id, _)| id)
            .unwrap()
    }

    /// The Group Input / Output nodes are a zone's interface — deleting them would strand the
    /// boundary with no way back, so `delete_node` refuses.
    #[test]
    fn group_io_nodes_are_undeletable() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("body has a Group Input node");
        let count = app.graph.node_count();
        app.delete_node(gi);
        assert!(
            app.edit_error.is_some(),
            "delete was refused with a message"
        );
        assert_eq!(
            app.graph.node(gi).map(|n| n.node_type()),
            Some(octans_core::GROUP_INPUT_TYPE),
            "the Group Input node is still there"
        );
        assert_eq!(app.graph.node_count(), count);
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
        // rename the Group Input's "a" port → "seed" via the port editor
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("body has a Group Input node");
        app.rename_group_port(gi.0, "a", "seed");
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

    /// Group I/O editing is generic across container kinds — including Map (the tracker's detect
    /// body). Adding a port to a Map body's Group Input works like any other zone.
    #[test]
    fn map_body_group_io_is_editable() {
        let mut app = OctansApp::from_scene(SceneKind::Tracker);
        let map = app
            .composite_branches
            .iter()
            .find(|(_, i)| i.kind == "map")
            .map(|(id, _)| *id)
            .expect("tracker has a map composite");
        app.enter_composite(map);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("map body has a Group Input node");
        let before = app.graph.node(gi).unwrap().outputs().len();
        app.add_group_port(gi.0, "gain", "octans.f64");
        assert_eq!(
            app.graph.node(gi).unwrap().outputs().len(),
            before + 1,
            "the Map body's Group Input gained a port"
        );
    }

    /// The Group I/O port editor adds and removes ports on the node (the zone's interface).
    #[test]
    fn group_io_port_editor_adds_and_removes_ports() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("body has a Group Input node");
        let has = |app: &OctansApp, p: &str| {
            app.graph
                .node(gi)
                .unwrap()
                .outputs()
                .iter()
                .any(|s| s.name == p)
        };
        assert!(!has(&app, "extra"));
        app.add_group_port(gi.0, "extra", "octans.f64");
        assert!(has(&app, "extra"), "port added to the Group Input node");
        app.remove_group_port(gi.0, "extra");
        assert!(!has(&app, "extra"), "port removed again");
    }

    /// Group I/O ports can be reordered.
    #[test]
    fn group_io_ports_reorder() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .unwrap();
        app.add_group_port(gi.0, "a", "octans.f64");
        app.add_group_port(gi.0, "b", "octans.f64");
        let names = |app: &OctansApp| -> Vec<String> {
            app.graph
                .node(gi)
                .unwrap()
                .outputs()
                .iter()
                .map(|p| p.name.to_string())
                .collect()
        };
        let before = names(&app);
        let (ia, ib) = (
            before.iter().position(|n| n == "a").unwrap(),
            before.iter().position(|n| n == "b").unwrap(),
        );
        assert!(ia < ib, "a before b initially");
        app.move_group_port(gi.0, "a", false); // move `a` down
        let after = names(&app);
        assert!(
            after.iter().position(|n| n == "a").unwrap()
                > after.iter().position(|n| n == "b").unwrap(),
            "a moved after b: {after:?}"
        );
    }

    /// The Group I/O port editor can change an existing port's TYPE.
    #[test]
    fn group_io_port_editor_retypes_a_port() {
        let mut app = OctansApp::from_scene(SceneKind::Loops);
        let fib = fib_loop(&app);
        app.enter_composite(fib.0);
        let gi = app
            .graph
            .nodes()
            .find(|(_, n)| n.node_type() == octans_core::GROUP_INPUT_TYPE)
            .map(|(id, _)| id)
            .expect("body has a Group Input node");
        app.add_group_port(gi.0, "amt", "octans.f64");
        let ty = |app: &OctansApp| {
            app.graph
                .node(gi)
                .unwrap()
                .outputs()
                .iter()
                .find(|s| s.name == "amt")
                .map(|s| s.ty.id.to_string())
        };
        assert_eq!(ty(&app).as_deref(), Some("octans.f64"));
        app.retype_group_port(gi.0, "amt", "octans.i64");
        assert_eq!(
            ty(&app).as_deref(),
            Some("octans.i64"),
            "the port's type was changed"
        );
    }
}
