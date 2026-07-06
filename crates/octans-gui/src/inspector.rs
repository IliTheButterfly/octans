//! The Inspector — click a node to open a floating window showing its current outputs: `Image`s
//! rendered as textures, numeric values (`Pt3`/`Px`/scalars) read out, with a sparkline of each
//! component over recent ticks.

use crate::model::type_label;
use crate::OctansApp;
use eframe::egui::{self, Color32};
use octans_core::{NodeId, Value};
use octans_nodes::{Image, Pt3, Px};
use std::collections::VecDeque;

/// Extract a value's numeric components, if it's a type we can plot (for the sparklines/history).
pub(crate) fn scalar_components(v: &Value) -> Option<Vec<f64>> {
    if let Some(p) = v.downcast_ref::<Pt3>() {
        return Some(p.0.to_vec());
    }
    if let Some(p) = v.downcast_ref::<Px>() {
        return Some(p.0.to_vec());
    }
    macro_rules! prim {
        ($($t:ty),*) => {$(
            if let Some(x) = v.downcast_ref::<$t>() { return Some(vec![*x as f64]); }
        )*};
    }
    prim!(u8, u16, u32, u64, i32, i64, f32, f64);
    None
}

fn short(label: &str) -> &str {
    label.rsplit('.').next().unwrap_or(label)
}

/// Public wrapper for the canvas node-preview strip.
pub(crate) fn fmt_components_pub(c: &[f64]) -> String {
    fmt_components(c)
}

fn fmt_components(c: &[f64]) -> String {
    if c.len() == 1 {
        format!("{:.4}", c[0])
    } else {
        let parts: Vec<String> = c.iter().map(|v| format!("{v:.4}")).collect();
        format!("[{}]", parts.join(", "))
    }
}

fn component_color(i: usize) -> Color32 {
    match i {
        0 => Color32::from_rgb(230, 120, 120),
        1 => Color32::from_rgb(120, 210, 130),
        2 => Color32::from_rgb(120, 160, 240),
        _ => Color32::from_gray(200),
    }
}

/// A tiny dependency-free sparkline: one normalized polyline per component over recent ticks.
fn sparkline(ui: &mut egui::Ui, hist: &VecDeque<Vec<f64>>) {
    let n = hist.len();
    if n < 2 {
        return;
    }
    let ncomp = hist.back().map(|c| c.len()).unwrap_or(0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(240.0, 40.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, egui::CornerRadius::same(2), Color32::from_gray(28));
    for c in 0..ncomp {
        let vals: Vec<f64> = hist
            .iter()
            .map(|v| v.get(c).copied().unwrap_or(0.0))
            .collect();
        let mn = vals.iter().copied().fold(f64::INFINITY, f64::min);
        let mx = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let span = (mx - mn).max(1e-9);
        let pts: Vec<egui::Pos2> = vals
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let x = rect.left() + rect.width() * (i as f32 / (n - 1) as f32);
                let y = rect.bottom() - rect.height() * ((v - mn) / span) as f32;
                egui::pos2(x, y)
            })
            .collect();
        painter.add(egui::Shape::line(
            pts,
            egui::Stroke::new(1.0, component_color(c)),
        ));
    }
}

/// A scalar socket's current value, as the widget edits it.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum SocketVal {
    F(f64),
    U(u64),
    I(i64),
    B(bool),
}

struct SocketRow {
    port: String,
    ty_id: &'static str,
    val: SocketVal,
}

/// Read a port's effective value (per-instance override → port-spec default → zero).
pub(crate) fn socket_val(
    app: &OctansApp,
    node: NodeId,
    port: &str,
    ty_id: &str,
) -> Option<SocketVal> {
    let over = app.graph.input_default(node, port);
    let spec_default = app
        .graph
        .node(node)
        .and_then(|n| n.inputs().into_iter().find(|p| p.name == port))
        .and_then(|p| p.default);
    let read = |f: &dyn Fn(&Value) -> Option<SocketVal>| {
        over.and_then(f)
            .or_else(|| spec_default.as_ref().and_then(f))
    };
    match ty_id {
        "octans.f64" => Some(
            read(&|v| v.downcast_ref::<f64>().map(|x| SocketVal::F(*x)))
                .unwrap_or(SocketVal::F(0.0)),
        ),
        "octans.f32" => Some(
            read(&|v| v.downcast_ref::<f32>().map(|x| SocketVal::F(*x as f64)))
                .unwrap_or(SocketVal::F(0.0)),
        ),
        "octans.u8" => Some(
            read(&|v| v.downcast_ref::<u8>().map(|x| SocketVal::U(*x as u64)))
                .unwrap_or(SocketVal::U(0)),
        ),
        "octans.u16" => Some(
            read(&|v| v.downcast_ref::<u16>().map(|x| SocketVal::U(*x as u64)))
                .unwrap_or(SocketVal::U(0)),
        ),
        "octans.u32" => Some(
            read(&|v| v.downcast_ref::<u32>().map(|x| SocketVal::U(*x as u64)))
                .unwrap_or(SocketVal::U(0)),
        ),
        "octans.u64" => Some(
            read(&|v| v.downcast_ref::<u64>().map(|x| SocketVal::U(*x))).unwrap_or(SocketVal::U(0)),
        ),
        "octans.i32" => Some(
            read(&|v| v.downcast_ref::<i32>().map(|x| SocketVal::I(*x as i64)))
                .unwrap_or(SocketVal::I(0)),
        ),
        "octans.i64" => Some(
            read(&|v| v.downcast_ref::<i64>().map(|x| SocketVal::I(*x))).unwrap_or(SocketVal::I(0)),
        ),
        "octans.bool" => Some(
            read(&|v| v.downcast_ref::<bool>().map(|x| SocketVal::B(*x)))
                .unwrap_or(SocketVal::B(false)),
        ),
        _ => None,
    }
}

/// Wrap an edited socket value back into a typed engine `Value`.
pub(crate) fn socket_value(ty_id: &str, val: SocketVal) -> Option<Value> {
    Some(match (ty_id, val) {
        ("octans.f64", SocketVal::F(x)) => Value::new(x),
        ("octans.f32", SocketVal::F(x)) => Value::new(x as f32),
        ("octans.u8", SocketVal::U(x)) => Value::new(x.min(255) as u8),
        ("octans.u16", SocketVal::U(x)) => Value::new(x.min(u16::MAX as u64) as u16),
        ("octans.u32", SocketVal::U(x)) => Value::new(x.min(u32::MAX as u64) as u32),
        ("octans.u64", SocketVal::U(x)) => Value::new(x),
        ("octans.i32", SocketVal::I(x)) => {
            Value::new(x.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
        }
        ("octans.i64", SocketVal::I(x)) => Value::new(x),
        ("octans.bool", SocketVal::B(x)) => Value::new(x),
        _ => return None,
    })
}

impl OctansApp {
    /// The scalar config params of a node that are worth editing directly ON the node in the graph
    /// (Blender shows value fields on the node): bool / int / float. Returns
    /// `(field name, kind, current json value)`. Everything richer stays in the properties panel.
    pub(crate) fn node_scalar_params(
        &self,
        id: usize,
    ) -> Vec<(String, octans_core::ParamKind, serde_json::Value)> {
        let Some(node) = self.graph.node(NodeId(id)) else {
            return Vec::new();
        };
        let Some(schema) = node.param_schema() else {
            return Vec::new();
        };
        let cfg = node.to_json();
        schema
            .fields
            .into_iter()
            .filter(|f| {
                matches!(
                    f.kind,
                    octans_core::ParamKind::Bool
                        | octans_core::ParamKind::Int { .. }
                        | octans_core::ParamKind::Float { .. }
                        | octans_core::ParamKind::Enum { .. }
                )
            })
            .map(|f| {
                let cur = cfg
                    .get(f.name)
                    .cloned()
                    .unwrap_or_else(|| f.kind.default_json());
                (f.name.to_string(), f.kind, cur)
            })
            .collect()
    }

    /// Set one config field of a node from the canvas (the on-node value fields), rebuilding the
    /// Replace node `id`'s whole config (a full `ParamEdit`, non-coalescing) — used by batch
    /// "copy settings to selected". Pruning invalidated wires like `set_param_field`. No-op if the
    /// config is unchanged or the node can't be rebuilt.
    fn apply_full_config(&mut self, id: usize, after: serde_json::Value) {
        let Some(node) = self.graph.node(NodeId(id)) else {
            return;
        };
        let type_id = node.node_type().to_string();
        let before = node.to_json();
        if before == after {
            return;
        }
        let (ins, outs) = (node.inputs(), node.outputs());
        let Some(new_node) = self.node_registry.build(&type_id, &after) else {
            return;
        };
        let sig = |ps: &[octans_core::PortSpec]| -> Vec<(String, octans_core::TypeSpec)> {
            ps.iter()
                .map(|p| (p.name.to_string(), p.ty.clone()))
                .collect()
        };
        let ports_changed =
            sig(&ins) != sig(&new_node.inputs()) || sig(&outs) != sig(&new_node.outputs());
        self.graph.replace_node(NodeId(id), new_node);
        let dropped: Vec<crate::history::EdgeRec> = if ports_changed {
            self.graph
                .prune_orphan_edges(NodeId(id))
                .into_iter()
                .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
                .collect()
        } else {
            Vec::new()
        };
        self.push_edit(crate::history::EditAction::ParamEdit {
            id,
            type_id,
            before,
            after,
            dropped_edges: dropped,
        });
    }

    /// How many other selected nodes share the active node's type (batch-edit targets).
    pub(crate) fn copy_settings_targets(&self) -> usize {
        let Some(active) = self.selected else {
            return 0;
        };
        let Some(ty) = self.graph.node(active).map(|n| n.node_type()) else {
            return 0;
        };
        self.sel_set
            .iter()
            .filter(|&&i| i != active.0)
            .filter(|&&i| self.graph.node(NodeId(i)).map(|n| n.node_type()) == Some(ty))
            .count()
    }

    /// Blender's "Copy to Selected": push the active node's config onto every OTHER selected node
    /// of the same type, as ONE undo step.
    pub(crate) fn copy_settings_to_selected(&mut self) {
        let Some(active) = self.selected else { return };
        let Some(src) = self.graph.node(active) else {
            return;
        };
        let type_id = src.node_type().to_string();
        let cfg = src.to_json();
        let targets: Vec<usize> = self
            .sel_set
            .iter()
            .copied()
            .filter(|&i| i != active.0)
            .filter(|&i| {
                self.graph.node(NodeId(i)).map(|n| n.node_type()) == Some(type_id.as_str())
            })
            .collect();
        if targets.is_empty() {
            self.edit_error = Some("select 2+ nodes of the same type to copy settings".into());
            return;
        }
        self.batched(|app| {
            for t in targets {
                app.apply_full_config(t, cfg.clone());
            }
        });
        self.rebuild_after_edit();
        self.io_status = Some("copied settings to the selection".into());
    }

    /// node and recording an undoable, coalescing `ParamEdit` — mirrors the properties-panel path.
    pub(crate) fn set_param_field(&mut self, id: usize, field: &str, value: serde_json::Value) {
        let Some(node) = self.graph.node(NodeId(id)) else {
            return;
        };
        let type_id = node.node_type().to_string();
        let before = node.to_json();
        let mut after = before.clone();
        match after.as_object_mut() {
            Some(obj) => {
                obj.insert(field.to_string(), value);
            }
            None => return,
        }
        let (ins, outs) = (node.inputs(), node.outputs());
        let Some(new_node) = self.node_registry.build(&type_id, &after) else {
            return;
        };
        let sig = |ps: &[octans_core::PortSpec]| -> Vec<(String, octans_core::TypeSpec)> {
            ps.iter()
                .map(|p| (p.name.to_string(), p.ty.clone()))
                .collect()
        };
        let ports_changed =
            sig(&ins) != sig(&new_node.inputs()) || sig(&outs) != sig(&new_node.outputs());
        self.graph.replace_node(NodeId(id), new_node);
        let dropped: Vec<crate::history::EdgeRec> = if ports_changed {
            self.graph
                .prune_orphan_edges(NodeId(id))
                .into_iter()
                .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
                .collect()
        } else {
            Vec::new()
        };
        use crate::history::EditAction;
        let coalesced = matches!(
            self.undo_stack.last(),
            Some(EditAction::ParamEdit { id: eid, .. }) if *eid == id
        );
        if coalesced {
            if let Some(EditAction::ParamEdit {
                after: a,
                dropped_edges,
                ..
            }) = self.undo_stack.last_mut()
            {
                *a = after;
                for d in dropped {
                    if !dropped_edges.contains(&d) {
                        dropped_edges.push(d);
                    }
                }
                self.redo_stack.clear();
            }
        } else {
            self.push_edit(EditAction::ParamEdit {
                id,
                type_id,
                before,
                after,
                dropped_edges: dropped,
            });
        }
        if ports_changed {
            self.view = crate::model::ViewGraph::from_graph(&self.graph);
            self.relayout();
        }
        self.recompile();
    }

    fn show_image(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        key: (usize, &'static str),
        img: &Image,
    ) {
        let color = egui::ColorImage {
            size: [img.w, img.h],
            pixels: img.px.iter().map(|&g| Color32::from_gray(g)).collect(),
        };
        let opts = egui::TextureOptions::NEAREST;
        let tc = self.tick_count;
        let name = format!("img-{}-{}", key.0, key.1);
        match self.textures.get_mut(&key) {
            Some(e) if e.0 == tc => {}
            Some(e) => {
                e.1.set(color, opts);
                e.0 = tc;
            }
            None => {
                let h = ctx.load_texture(name, color, opts);
                self.textures.insert(key, (tc, h));
            }
        }
        let handle = &self.textures[&key].1;
        let st = egui::load::SizedTexture::new(handle.id(), handle.size_vec2());
        ui.add(egui::Image::new(st).max_width(240.0));
        ui.weak(format!("{}×{}", img.w, img.h));
    }

    /// The Blender-style properties region (right side panel, 🔧 tab): everything about the
    /// current selection — identity, parameters, sockets, live outputs.
    pub(crate) fn properties_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        // A Group Input / Output node selected inside a body → edit the zone's interface ports.
        if !self.edit_stack.is_empty() {
            if let Some(sel) = self.selected {
                let is_gio = self.graph.node(sel).is_some_and(|n| {
                    matches!(
                        n.node_type(),
                        octans_core::GROUP_INPUT_TYPE | octans_core::GROUP_OUTPUT_TYPE
                    )
                });
                if is_gio {
                    self.group_io_port_editor(ui, sel.0);
                    return;
                }
            }
        }
        // A node selected INSIDE a composite container edits the backing template.
        if self.body_sel.is_some() {
            self.body_node_properties(ui);
            return;
        }
        // Multi-selection: align / distribute tools (Blender's node-align).
        if self.sel_set.len() >= 2 {
            ui.heading(format!("{} nodes selected", self.sel_set.len()));
            ui.label(egui::RichText::new("align").small().strong());
            let mut align: Option<&str> = None;
            ui.horizontal(|ui| {
                if ui.button("⬅").on_hover_text("align left").clicked() {
                    align = Some("left");
                }
                if ui.button("➡").on_hover_text("align right").clicked() {
                    align = Some("right");
                }
                if ui.button("⬆").on_hover_text("align top").clicked() {
                    align = Some("top");
                }
                if ui.button("⬇").on_hover_text("align bottom").clicked() {
                    align = Some("bottom");
                }
            });
            let mut dist: Option<bool> = None;
            ui.horizontal(|ui| {
                ui.label("distribute");
                if ui
                    .button("↔")
                    .on_hover_text("space evenly horizontally")
                    .clicked()
                {
                    dist = Some(true);
                }
                if ui
                    .button("↕")
                    .on_hover_text("space evenly vertically")
                    .clicked()
                {
                    dist = Some(false);
                }
            });
            if let Some(a) = align {
                self.align_selected(a);
            }
            if let Some(x) = dist {
                self.distribute_selected(x);
            }
            // Batch-edit: copy the active node's settings onto same-type siblings in the selection.
            let n_targets = self.copy_settings_targets();
            if n_targets > 0 {
                ui.separator();
                if ui
                    .button(format!("⧉ copy settings → {n_targets} same-type"))
                    .on_hover_text(
                        "push the active node's config onto every selected node of its type",
                    )
                    .clicked()
                {
                    self.copy_settings_to_selected();
                }
            }
            ui.separator();
            ui.small("(select a single node to edit its properties)");
        }
        let Some(sel) = self.selected else {
            if self.sel_set.len() < 2 {
                ui.weak("nothing selected");
                ui.small("click a node on the canvas — its properties appear here");
            }
            return;
        };
        // Read the node's identity/ports/config, then drop the borrow so the window closure can
        // take `&mut self` (texture cache, param edits, etc.).
        let (title, type_id, cfg, outs, schema, ins) = {
            let Some(node) = self.graph.node(sel) else {
                self.selected = None;
                return;
            };
            (
                format!("{} #{}", short(node.node_type()), sel.0),
                node.node_type(),
                node.to_json(),
                node.outputs(),
                node.param_schema(),
                node.inputs(),
            )
        };
        // Editable sockets: unconnected scalar inputs of primitive type.
        let mut sockets: Vec<SocketRow> = ins
            .iter()
            .filter(|p| {
                !self
                    .graph
                    .edges()
                    .any(|e| e.to == sel && e.to_port == p.name)
            })
            .filter_map(|p| {
                socket_val(self, sel, p.name, p.ty.id).map(|val| SocketRow {
                    port: p.name.to_string(),
                    ty_id: p.ty.id,
                    val,
                })
            })
            .collect();
        // (Re)load the editable config when the selection changes.
        if self.param_edit.as_ref().map(|(n, _)| *n) != Some(sel.0) {
            self.param_edit = Some((sel.0, cfg.clone()));
            self.branch_tab = 0;
        }

        let mut delete = false;
        let mut params_changed = false;
        let types = self.type_list();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let mut toggle_mute = false;
                ui.horizontal(|ui| {
                    ui.heading(&title);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .button("🗑")
                            .on_hover_text("delete node (or press Delete)")
                            .clicked()
                        {
                            delete = true;
                        }
                        let muted = self.graph.is_muted(sel);
                        if ui
                            .selectable_label(muted, "🔇")
                            .on_hover_text("mute / bypass (M) — passes input straight through")
                            .clicked()
                        {
                            toggle_mute = true;
                        }
                    });
                });
                if toggle_mute {
                    let muted = !self.graph.is_muted(sel);
                    self.graph.set_muted(sel, muted);
                    if self.compile_error.is_some() {
                        self.recompile();
                    }
                    self.push_edit(crate::history::EditAction::SetMuted { id: sel.0, muted });
                }
                // Rename + color tag (Blender: name your nodes, color-code them).
                ui.horizontal(|ui| {
                    ui.label("label");
                    let mut label = self.node_labels.get(&sel.0).cloned().unwrap_or_default();
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut label)
                                .hint_text(short(type_id))
                                .desired_width(150.0),
                        )
                        .changed()
                    {
                        if label.trim().is_empty() {
                            self.node_labels.remove(&sel.0);
                        } else {
                            self.node_labels.insert(sel.0, label);
                        }
                    }
                    let mut col = self
                        .node_colors
                        .get(&sel.0)
                        .copied()
                        .unwrap_or([56, 62, 74]);
                    if ui.color_edit_button_srgb(&mut col).changed() {
                        self.node_colors.insert(sel.0, col);
                    }
                    if self.node_colors.contains_key(&sel.0)
                        && ui.small_button("✕").on_hover_text("clear color").clicked()
                    {
                        self.node_colors.remove(&sel.0);
                    }
                });
                ui.separator();

                // Composite nodes (map/loop/strategy/branch switch): count, branch list with
                // add/remove/reorder/swap, fullscreen/collapse. Feedback ends get their
                // element/initial editors.
                self.composite_properties_section(ui, sel);
                self.feedback_properties_section(ui, sel);

                // Parameters (editable config): schema-driven widgets when the node has a
                // `ParamSchema` (docs as tooltips, sliders for ranged fields), generic JSON
                // editor otherwise.
                if let Some((_, val)) = self.param_edit.as_mut() {
                    let empty =
                        val.is_null() || val.as_object().map(|o| o.is_empty()).unwrap_or(false);
                    if empty {
                        ui.weak("no editable parameters");
                    } else {
                        ui.strong("parameters");
                        params_changed = match self.property_renderers.node_editor(type_id) {
                            Some(editor) => editor(ui, val, &types),
                            None => {
                                let ctx = crate::params::RenderCtx {
                                    types: &types,
                                    renderers: &self.property_renderers,
                                };
                                match &schema {
                                    Some(s) => crate::params::schema_editor(ui, s, val, &ctx),
                                    None => crate::params::json_editor(ui, val),
                                }
                            }
                        };
                    }
                    ui.separator();
                }

                if !sockets.is_empty() {
                    ui.strong("inputs");
                    egui::Grid::new("socket-grid")
                        .num_columns(2)
                        .show(ui, |ui| {
                            for row in sockets.iter_mut() {
                                ui.label(&row.port);
                                match &mut row.val {
                                    SocketVal::F(x) => {
                                        ui.add(egui::DragValue::new(x).speed(0.05));
                                    }
                                    SocketVal::U(x) => {
                                        ui.add(egui::DragValue::new(x));
                                    }
                                    SocketVal::I(x) => {
                                        ui.add(egui::DragValue::new(x));
                                    }
                                    SocketVal::B(x) => {
                                        ui.checkbox(x, "");
                                    }
                                }
                                ui.end_row();
                            }
                        });
                    ui.separator();
                }

                if outs.is_empty() {
                    ui.weak("this node has no outputs (a sink)");
                    return;
                }
                for p in &outs {
                    ui.separator();
                    ui.strong(format!("{} : {}", p.name, type_label(&p.ty)));
                    let key = (sel.0, p.name);
                    let Some(val) = self.values.get(&key).cloned() else {
                        ui.weak("— not produced this tick");
                        continue;
                    };
                    if let Some(img) = val.downcast_ref::<Image>() {
                        self.show_image(ui, ctx, key, img);
                    } else if let Some(comps) = scalar_components(&val) {
                        ui.monospace(fmt_components(&comps));
                        if let Some(h) = self.history.get(&key) {
                            sparkline(ui, h);
                        }
                    } else {
                        ui.weak("(no preview for this type)");
                    }
                }
            });
        if delete {
            self.delete_node(sel);
            return;
        }
        // Apply socket edits: set the per-instance value, record a (coalesced) undo step, and
        // recompile only if the graph was previously invalid (an override can satisfy a
        // required input). Otherwise it's a LIVE tweak — no engine reset.
        for row in &sockets {
            let Some(cur) = socket_val(self, sel, &row.port, row.ty_id) else {
                continue;
            };
            if cur == row.val {
                continue;
            }
            let before = self.socket_json(sel, &row.port);
            let Some(v) = socket_value(row.ty_id, row.val) else {
                continue;
            };
            let _ = self.graph.set_input_default(sel, &row.port, v);
            let after = self.socket_json(sel, &row.port);
            use crate::history::EditAction;
            if let Some(EditAction::SocketEdit {
                node,
                port,
                after: a,
                ..
            }) = self.undo_stack.last_mut()
            {
                if *node == sel.0 && *port == row.port {
                    *a = after;
                    self.redo_stack.clear();
                } else {
                    self.push_edit(EditAction::SocketEdit {
                        node: sel.0,
                        port: row.port.clone(),
                        before,
                        after,
                    });
                }
            } else {
                self.push_edit(EditAction::SocketEdit {
                    node: sel.0,
                    port: row.port.clone(),
                    before,
                    after,
                });
            }
            if self.compile_error.is_some() {
                self.recompile();
            }
        }
        // Apply a parameter edit: rebuild the node from the edited config and swap it in.
        // Port-changing edits (arity, element type, LogFmt args) prune edges that no longer fit
        // — recorded in the undo step — and refresh the view; shape-preserving edits stay a
        // light recompile. Consecutive edits to the same node coalesce into one undo step (a
        // slider drag isn't 60 undos).
        if params_changed {
            if let Some((_, val)) = &self.param_edit {
                let after = val.clone();
                if let Some(node) = self.node_registry.build(type_id, &after) {
                    let sig =
                        |ps: &[octans_core::PortSpec]| -> Vec<(String, octans_core::TypeSpec)> {
                            ps.iter()
                                .map(|p| (p.name.to_string(), p.ty.clone()))
                                .collect()
                        };
                    let ports_changed =
                        sig(&ins) != sig(&node.inputs()) || sig(&outs) != sig(&node.outputs());
                    self.graph.replace_node(sel, node);
                    let dropped: Vec<crate::history::EdgeRec> = if ports_changed {
                        self.graph
                            .prune_orphan_edges(sel)
                            .into_iter()
                            .map(|(f, fp, t, tp)| (f.0, fp, t.0, tp))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    use crate::history::EditAction;
                    let coalesced = matches!(
                        self.undo_stack.last(),
                        Some(EditAction::ParamEdit { id, .. }) if *id == sel.0
                    );
                    if coalesced {
                        if let Some(EditAction::ParamEdit {
                            after: a,
                            dropped_edges,
                            ..
                        }) = self.undo_stack.last_mut()
                        {
                            *a = after.clone();
                            for d in dropped {
                                if !dropped_edges.contains(&d) {
                                    dropped_edges.push(d);
                                }
                            }
                            self.redo_stack.clear();
                        }
                    } else {
                        self.push_edit(EditAction::ParamEdit {
                            id: sel.0,
                            type_id: type_id.to_string(),
                            before: cfg.clone(),
                            after: after.clone(),
                            dropped_edges: dropped,
                        });
                    }
                    if ports_changed {
                        self.view = crate::model::ViewGraph::from_graph(&self.graph);
                        self.relayout();
                    }
                    self.recompile();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_components_handles_known_types() {
        assert_eq!(scalar_components(&Value::new(42u32)), Some(vec![42.0]));
        assert_eq!(scalar_components(&Value::new(1.5f64)), Some(vec![1.5]));
        assert_eq!(
            scalar_components(&Value::new(Pt3([1.0, 2.0, 3.0]))),
            Some(vec![1.0, 2.0, 3.0])
        );
        assert_eq!(
            scalar_components(&Value::new(Px([0.5, 0.25]))),
            Some(vec![0.5, 0.25])
        );
        // images aren't scalar — no sparkline
        assert!(scalar_components(&Value::new(Image {
            w: 1,
            h: 1,
            px: vec![0]
        }))
        .is_none());
    }
}

#[cfg(test)]
mod socket_tests {
    use crate::history::EditAction;
    use crate::scene::SceneKind;
    use crate::OctansApp;
    use octans_core::Value;

    #[test]
    fn socket_edit_is_live_and_undoable() {
        let mut app = OctansApp::from_scene(SceneKind::Diagnostics);
        let m = app.add_node_from_catalog("octans.math.math").unwrap();

        // Type 5.0 into the unwired `b` socket (as the inspector's apply path does).
        let before = app.socket_json(m, "b");
        assert!(before.is_none());
        app.graph
            .set_input_default(m, "b", Value::new(5.0f64))
            .unwrap();
        let after = app.socket_json(m, "b");
        assert_eq!(after, Some(serde_json::json!(5.0)));
        app.push_edit(EditAction::SocketEdit {
            node: m.0,
            port: "b".into(),
            before,
            after,
        });

        // Live: add(a=0 default, b=5) = 5, without any recompile having been needed.
        let e = app.engine.as_mut().unwrap();
        let out = *e
            .run_tick(&app.graph)
            .output(m, "value")
            .unwrap()
            .downcast_ref::<f64>()
            .unwrap();
        assert_eq!(out, 5.0);

        // Undo clears the socket → back to the port default (0).
        app.undo();
        assert!(app.graph.input_default(m, "b").is_none());
        let e = app.engine.as_mut().unwrap();
        let out = *e
            .run_tick(&app.graph)
            .output(m, "value")
            .unwrap()
            .downcast_ref::<f64>()
            .unwrap();
        assert_eq!(out, 0.0);

        // Redo restores it.
        app.redo();
        assert_eq!(app.socket_json(m, "b"), Some(serde_json::json!(5.0)));
    }
}
