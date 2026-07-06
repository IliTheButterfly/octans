//! Editor chrome: the bottom status bar and the Ctrl+F find/select overlay.

use crate::OctansApp;
use eframe::egui::{self, Color32};

impl OctansApp {
    /// A compact status bar: node/edge counts, selection, zoom, tick, and the live/compile state.
    pub(crate) fn status_bar_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let live = self.view.nodes.iter().filter(|n| !n.dead).count();
            ui.label(format!("◈ {live} nodes"));
            ui.separator();
            ui.label(format!("↳ {} wires", self.view.edges.len()));
            ui.separator();
            let sel = self.sel_set.len().max(self.selected.iter().count());
            if sel > 0 {
                ui.colored_label(crate::theme::ACCENT, format!("✓ {sel} selected"));
                ui.separator();
            }
            ui.label(format!("⊙ {:.0}%", self.camera.zoom * 100.0));
            ui.separator();
            ui.label(format!("⏱ tick {}", self.tick_count));
            if let Some(t) = &self.last_tick {
                ui.separator();
                ui.label(fmt_dur_status(t.latency));
                if !t.faulted.is_empty() {
                    ui.colored_label(
                        Color32::from_rgb(240, 90, 90),
                        format!("⚠ {}", t.faulted.len()),
                    );
                }
                if !t.skipped.is_empty() {
                    ui.colored_label(
                        Color32::from_rgb(200, 200, 120),
                        format!("⤼ {}", t.skipped.len()),
                    );
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                match &self.compile_error {
                    Some(_) => {
                        ui.colored_label(Color32::from_rgb(240, 120, 120), "● compile error");
                    }
                    None => {
                        ui.colored_label(Color32::from_rgb(120, 200, 130), "● ready");
                    }
                }
                ui.weak("Shift+A add · F link · Ctrl+F find · ? help");
            });
        });
    }

    /// The Ctrl+F find overlay — type to select every node whose label matches.
    pub(crate) fn find_window(&mut self, ctx: &egui::Context) {
        if !self.show_find {
            return;
        }
        let mut open = true;
        let mut apply = false;
        egui::Window::new("🔍 find nodes")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 48.0))
            .show(ctx, |ui| {
                let resp = ui.text_edit_singleline(&mut self.find_query);
                resp.request_focus();
                if resp.changed() || resp.lost_focus() {
                    apply = true;
                }
                ui.small("selects every node whose type/label contains the query");
            });
        if apply && !self.find_query.is_empty() {
            let q = self.find_query.to_lowercase();
            self.sel_set.clear();
            for vn in &self.view.nodes {
                if vn.dead {
                    continue;
                }
                let label = self
                    .node_labels
                    .get(&vn.id.0)
                    .cloned()
                    .unwrap_or_else(|| vn.label.clone());
                if label.to_lowercase().contains(&q) {
                    self.sel_set.insert(vn.id.0);
                }
            }
            self.selected = None;
            if !self.sel_set.is_empty() {
                self.fit_selection();
            }
        }
        if !open || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_find = false;
        }
    }

    /// Frame the current selection in view (used after a find, and by Numpad-Period). Considers
    /// the active node as well as the multi-select set; falls back to fit-all when empty.
    pub(crate) fn fit_selection(&mut self) {
        let mut bounds: Option<egui::Rect> = None;
        for id in self.selection_ids() {
            if let Some(r) = self.layout.rects.get(id) {
                bounds = Some(bounds.map_or(*r, |b| b.union(*r)));
            }
        }
        let Some(b) = bounds else {
            self.fit_view();
            return;
        };
        let avail = self.canvas_size.max(egui::vec2(200.0, 200.0));
        let zoom = (((avail.x - 120.0) / b.width().max(1.0))
            .min((avail.y - 120.0) / b.height().max(1.0)))
        .clamp(0.2, 1.5);
        self.camera.zoom = zoom;
        self.camera.pan = egui::vec2(60.0, 60.0) - b.min.to_vec2() * zoom;
    }

    /// Pin every live node's CURRENT laid-out position into `manual_pos`. Auto-layout is
    /// edge-driven, so an un-pinned node re-flows whenever an edge changes (cut a wire → nodes
    /// jump). Pinning freezes placements; only an explicit tidy re-flows. Called once at startup so
    /// the demo scenes are the ONLY thing auto-laid — everything after keeps its position.
    pub(crate) fn pin_positions(&mut self) {
        let pins: Vec<(usize, egui::Pos2)> = self
            .view
            .nodes
            .iter()
            .filter(|v| !v.dead)
            .filter_map(|v| self.layout.rects.get(v.id.0).map(|r| (v.id.0, r.min)))
            .collect();
        for (id, pos) in pins {
            self.manual_pos.insert(id, pos);
        }
    }

    /// Re-run the automatic layout, discarding manual positions (Blender-ish "tidy"), then PIN the
    /// result so later structural edits don't re-flow it.
    pub(crate) fn tidy_layout(&mut self) {
        self.manual_pos.clear();
        self.relayout();
        self.pin_positions();
        self.fit_view();
    }
}

fn fmt_dur_status(d: std::time::Duration) -> String {
    crate::fmt_dur(d)
}
