//! The node palette — search, browse by category, ➕ to add. Includes a **structural** section
//! where Gather/Scatter/Switch are instantiated with a chosen element type and arity (via the
//! engine's `new_dyn` constructors), so parallel fan-in/out is buildable from the UI.

use crate::model::type_label;
use crate::OctansApp;
use eframe::egui::{self, Color32};

impl OctansApp {
    pub(crate) fn palette_window(&mut self, ctx: &egui::Context) {
        if !self.show_palette {
            return;
        }
        let mut open = true;
        let mut to_add: Option<&'static str> = None;
        let mut structural: Option<&'static str> = None;

        egui::Window::new("node palette")
            .open(&mut open)
            .default_width(320.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("🔍");
                    ui.text_edit_singleline(&mut self.palette_filter);
                    if ui.small_button("✕").clicked() {
                        self.palette_filter.clear();
                    }
                });
                ui.separator();

                // --- structural: placed plain, configured in the properties panel (Blender:
                // create first, modify after) ---
                ui.strong("structural");
                ui.horizontal(|ui| {
                    if ui
                        .button("➕ feedback")
                        .on_hover_text(
                            "a z⁻¹ pair: the reader emits what the writer received last tick \
                             (element type editable in properties)",
                        )
                        .clicked()
                    {
                        structural = Some("feedback");
                    }
                    ui.weak("gather/scatter/switch are in `core` below — set type & arity in 🔧");
                });
                // Blank zones — created empty (a Group Input → Group Output passthrough) with no
                // template; double-click / ↳ edit to go inside and add nodes.
                ui.horizontal_wrapped(|ui| {
                    for (label, kind, tip) in [
                        (
                            "▣ group",
                            "group",
                            "a reusable group node — enter to build its body",
                        ),
                        ("🔁 loop", "loop", "a repeat zone (iteration count in 🔧)"),
                        (
                            "🌀 sim",
                            "sim",
                            "a simulation zone — state persists across ticks (feedback each tick)",
                        ),
                        ("∥ map", "map", "a data-parallel fan-out over a vector"),
                        (
                            "🔀 switch",
                            "branch_switch",
                            "an N-case switch (a `select` input picks the case)",
                        ),
                        (
                            "🔘 if/else",
                            "bool_switch",
                            "a boolean switch (false / true branches)",
                        ),
                        (
                            "⚖ strategy",
                            "strategy",
                            "a Pyxis-tunable set of interchangeable bodies",
                        ),
                    ] {
                        if ui.button(label).on_hover_text(tip).clicked() {
                            structural = Some(kind);
                        }
                    }
                });
                ui.separator();

                // --- group templates: capture / instantiate / map / loop ---
                self.templates_section(ui);
                ui.separator();

                // --- catalog, filtered + grouped ---
                let filter = self.palette_filter.to_lowercase();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (category, classes) in self.catalog.by_category() {
                            let visible: Vec<_> = classes
                                .iter()
                                .filter(|c| {
                                    filter.is_empty()
                                        || c.display_name.contains(&filter)
                                        || c.type_id.contains(&filter)
                                })
                                .collect();
                            if visible.is_empty() {
                                continue;
                            }
                            egui::CollapsingHeader::new(category)
                                .default_open(!filter.is_empty() || category != "std")
                                .show(ui, |ui| {
                                    for c in visible {
                                        ui.horizontal(|ui| {
                                            if ui
                                                .small_button("➕")
                                                .on_hover_text("add to graph")
                                                .clicked()
                                            {
                                                to_add = Some(c.type_id);
                                            }
                                            ui.strong(&c.display_name);
                                            ui.weak(c.type_id);
                                        });
                                        for (name, ty, opt) in &c.inputs {
                                            let o = if *opt { " ?" } else { "" };
                                            ui.colored_label(
                                                Color32::from_gray(150),
                                                format!("    ‹ {name}: {}{o}", type_label(ty)),
                                            );
                                        }
                                        for (name, ty) in &c.outputs {
                                            ui.colored_label(
                                                Color32::from_rgb(150, 190, 150),
                                                format!("    › {name}: {}", type_label(ty)),
                                            );
                                        }
                                        ui.add_space(4.0);
                                    }
                                });
                        }
                    });
            });
        if !open {
            self.show_palette = false;
        }

        // Apply adds after the window closure (avoids borrowing self.graph while iterating
        // self.catalog). Append-only — safe w.r.t. NodeId indices — recorded + recompiled.
        // Palette adds have no cursor, so drop the new node in the current view (not the graph
        // origin). One undo step (AddNode + placement) via `batched`.
        if let Some(type_id) = to_add {
            self.batched(|app| {
                if let Some(id) = app.add_node_from_catalog(type_id) {
                    app.place_in_view(id);
                }
            });
            self.relayout();
        }
        if let Some(type_id) = structural {
            match type_id {
                "feedback" => self.add_feedback_ui(),
                // Blank composites: create an empty template and place a zone over it, so
                // loops/switches/groups exist BEFORE any template does.
                "group" | "loop" | "sim" | "branch_switch" | "bool_switch" | "strategy" | "map" => {
                    self.add_blank_zone(type_id)
                }
                _ => {
                    let cfg = serde_json::json!({
                        "elem": self.palette_elem,
                        "arity": self.palette_arity,
                    });
                    self.batched(|app| {
                        if let Some(id) = app.add_node_with_config(type_id, cfg) {
                            app.place_in_view(id);
                        }
                    });
                    self.relayout();
                }
            }
        }
    }
}
