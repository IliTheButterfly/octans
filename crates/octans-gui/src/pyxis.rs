//! The Pyxis autotuner panel — trigger a tune, watch per-variant benchmarks, and switch variants
//! live. Only shown when the scene has `Strategy` nodes.
//!
//! The autotuner benchmarks each variant on *this* hardware and keeps the fastest one whose outputs
//! still match the reference (variant 0) — so the panel shows both speed bars and a verified /
//! rejected verdict, not just a winner.

use crate::{fmt_dur, OctansApp};
use eframe::egui::{self, Color32};
use octans_core::TuneConfig;

impl OctansApp {
    pub(crate) fn autotuner_ui(&mut self, ui: &mut egui::Ui) {
        if self.strategies.is_empty() {
            return;
        }
        ui.strong("Pyxis · autotuner");
        ui.horizontal(|ui| {
            // Unbounded — a big warmup/trials count just tunes longer (progress bar below).
            ui.label("warmup");
            ui.add(egui::DragValue::new(&mut self.tune_warmup));
            ui.label("trials");
            ui.add(egui::DragValue::new(&mut self.tune_trials));
        });

        // Start a tune: build an INCREMENTAL tuner. It's stepped + shown as a MODAL (see
        // `tune_modal`) so background clicks can't select a variant mid-benchmark and corrupt it.
        if ui.button("⏱ Tune").clicked() && self.engine.is_some() && !self.strategies.is_empty() {
            let cfg = TuneConfig {
                warmup: self.tune_warmup,
                trials: self.tune_trials,
            };
            self.tune_run = Some(octans_core::Tuner::new(&self.strategies, cfg));
        }

        for (node, handle) in &self.strategies {
            ui.separator();
            ui.label(format!("strategy #{}", node.0));

            // The variant's DISPLAY name is the case's tab label when set (the internal branch
            // template is an auto-generated `·zoneN` for user-built strategies) — falling back to
            // the handle's baked name. So renaming a tab renames the variant here too.
            let info = self.composite_branches.get(&node.0);
            let vname = |v: usize| -> String {
                info.and_then(|i| i.labels.get(v))
                    .filter(|s| !s.is_empty())
                    .cloned()
                    .unwrap_or_else(|| handle.variant_name(v).to_string())
            };

            // Live A/B: select a variant immediately (atomic, no recompile).
            let sel = handle.selected();
            ui.horizontal_wrapped(|ui| {
                for v in 0..handle.variant_count() {
                    if ui.selectable_label(sel == v, vname(v)).clicked() {
                        handle.select(v);
                    }
                }
            });

            if let Some(res) = self.tune_results.get(&node.0) {
                let max = res
                    .per_variant_best
                    .iter()
                    .max()
                    .copied()
                    .unwrap_or_default()
                    .as_secs_f64()
                    .max(1e-9);
                for v in 0..handle.variant_count() {
                    let d = res.per_variant_best.get(v).copied().unwrap_or_default();
                    let rejected = res.rejected.contains(&v);
                    let chosen = res.chosen == v;
                    let (tag, color) = if rejected {
                        ("✗ ≠ ref", Color32::from_rgb(220, 100, 100))
                    } else if chosen {
                        ("✓ chosen", Color32::from_rgb(232, 194, 64))
                    } else {
                        ("✓ verified", Color32::from_gray(150))
                    };
                    let frac = (d.as_secs_f64() / max) as f32;
                    ui.add(egui::ProgressBar::new(frac).fill(color).text(format!(
                        "{}  {}  {tag}",
                        vname(v),
                        fmt_dur(d)
                    )));
                }
            } else {
                ui.weak("press Tune to benchmark variants");
            }
        }
    }

    /// Drive + display an in-flight tune as a MODAL, so background clicks can't select a variant
    /// mid-benchmark (which would corrupt the measurement). Steps a time-boxed chunk per frame so
    /// the UI stays responsive; Esc / backdrop-click / ✕ cancels. Called every frame from `update`.
    pub(crate) fn tune_modal(&mut self, ctx: &egui::Context) {
        let Some(mut run) = self.tune_run.take() else {
            return;
        };
        // Step a bounded slice of ticks (≥ 1) so the rest of the frame stays responsive.
        let budget = std::time::Duration::from_millis(60);
        let start = std::time::Instant::now();
        if let Some(engine) = self.engine.as_mut() {
            loop {
                if run.step(engine, &self.graph) || start.elapsed() >= budget {
                    break;
                }
            }
        }
        if run.is_done() {
            self.tune_results.clear();
            for r in run.into_results() {
                self.tune_results.insert(r.node.0, r);
            }
            let tick = self.engine.as_mut().map(|e| e.run_tick(&self.graph));
            if let Some(tick) = tick {
                self.ingest_tick(tick);
            }
            return; // modal closes; tune_run stays None
        }
        let frac = run.frac();
        let mut cancel = false;
        let resp =
            egui::containers::Modal::new(egui::Id::new("pyxis-tune-modal")).show(ctx, |ui| {
                ui.set_width(260.0);
                ui.heading("Pyxis · tuning");
                ui.add(egui::ProgressBar::new(frac).text(format!("{:.0}%", frac * 100.0)));
                ui.small(
                    "benchmarking each variant — inputs are blocked so a stray click can't skew it",
                );
                if ui.button("✕ cancel").clicked() {
                    cancel = true;
                }
            });
        // Esc / click outside also cancels (drop the tuner; results left unchanged).
        if cancel || resp.should_close() {
            return;
        }
        ctx.request_repaint();
        self.tune_run = Some(run);
    }
}
