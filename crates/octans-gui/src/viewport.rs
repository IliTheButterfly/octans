//! A minimal 3D viewport (🧊): every `Pt3` output in the graph is drawn as a trail in an
//! orbitable projection, alongside `camera_sim` positions — the tracker's world, live. Pure
//! painter math (no GPU dependency beyond what egui already uses).

use crate::OctansApp;
use eframe::egui::{self, Color32, Pos2, Stroke, Vec2};
use octans_nodes::Pt3;

/// Orbit-project a world point: yaw around +y, then pitch, then orthographic scale.
pub(crate) fn project(p: [f64; 3], yaw: f32, pitch: f32, scale: f32, center: Pos2) -> Pos2 {
    let (x, y, z) = (p[0] as f32, p[1] as f32, p[2] as f32);
    let (sy, cy) = yaw.sin_cos();
    let xr = x * cy + z * sy;
    let zr = -x * sy + z * cy;
    let (sp, cp) = pitch.sin_cos();
    let yr = y * cp - zr * sp;
    center + Vec2::new(xr * scale, -yr * scale)
}

fn trail_color(i: usize) -> Color32 {
    const C: [Color32; 5] = [
        Color32::from_rgb(240, 180, 70),
        Color32::from_rgb(120, 200, 255),
        Color32::from_rgb(150, 230, 140),
        Color32::from_rgb(230, 130, 200),
        Color32::from_rgb(200, 200, 120),
    ];
    C[i % C.len()]
}

impl OctansApp {
    pub(crate) fn viewport_window(&mut self, ctx: &egui::Context) {
        if !self.show_viewport {
            return;
        }
        let mut open = true;
        egui::Window::new("3D view")
            .open(&mut open)
            .default_size(egui::vec2(360.0, 300.0))
            .resizable(true)
            .show(ctx, |ui| {
                let (resp, painter) = ui.allocate_painter(
                    ui.available_size().max(egui::vec2(200.0, 160.0)),
                    egui::Sense::drag(),
                );
                if resp.dragged() {
                    self.vp_yaw += resp.drag_delta().x * 0.01;
                    self.vp_pitch = (self.vp_pitch + resp.drag_delta().y * 0.01).clamp(-1.4, 1.4);
                }
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 && resp.hovered() {
                    self.vp_scale = (self.vp_scale * (1.0 + scroll * 0.002)).clamp(2.0, 400.0);
                }

                painter.rect_filled(
                    resp.rect,
                    egui::CornerRadius::same(3),
                    Color32::from_gray(16),
                );
                let center = resp.rect.center();
                let prj =
                    |p: [f64; 3]| project(p, self.vp_yaw, self.vp_pitch, self.vp_scale, center);

                // axes: x red, y green, z blue
                for (axis, col) in [
                    ([1.0, 0.0, 0.0], Color32::from_rgb(220, 90, 90)),
                    ([0.0, 1.0, 0.0], Color32::from_rgb(90, 200, 90)),
                    ([0.0, 0.0, 1.0], Color32::from_rgb(100, 140, 240)),
                ] {
                    painter.line_segment([prj([0.0; 3]), prj(axis)], Stroke::new(1.0, col));
                }

                // camera_sim positions (from their configs)
                for (id, node) in self.graph.nodes() {
                    if node.node_type() != "octans.track.camera_sim" {
                        continue;
                    }
                    let cfg = node.to_json();
                    let Some(c) = cfg.get("center").and_then(|v| {
                        let a = v.as_array()?;
                        Some([
                            a.first()?.as_f64()?,
                            a.get(1)?.as_f64()?,
                            a.get(2)?.as_f64()?,
                        ])
                    }) else {
                        continue;
                    };
                    let s = prj(c);
                    painter.rect_filled(
                        egui::Rect::from_center_size(s, egui::vec2(7.0, 7.0)),
                        egui::CornerRadius::same(1),
                        Color32::from_gray(220),
                    );
                    painter.text(
                        s + Vec2::new(6.0, -6.0),
                        egui::Align2::LEFT_BOTTOM,
                        format!("cam#{}", id.0),
                        egui::FontId::monospace(9.0),
                        Color32::from_gray(170),
                    );
                }

                // Pt3 trails from the value history (only ports whose current value is a Pt3)
                let mut ti = 0usize;
                for ((nid, port), val) in &self.values {
                    if val.downcast_ref::<Pt3>().is_none() {
                        continue;
                    }
                    let col = trail_color(ti);
                    ti += 1;
                    if let Some(hist) = self.history.get(&(*nid, *port)) {
                        let pts: Vec<Pos2> = hist
                            .iter()
                            .filter(|c| c.len() == 3)
                            .map(|c| prj([c[0], c[1], c[2]]))
                            .collect();
                        if pts.len() >= 2 {
                            painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.2, col)));
                        }
                        if let Some(&last) = pts.last() {
                            painter.circle_filled(last, 3.5, col);
                            painter.text(
                                last + Vec2::new(6.0, 0.0),
                                egui::Align2::LEFT_CENTER,
                                format!("#{nid}.{port}"),
                                egui::FontId::monospace(9.0),
                                col,
                            );
                        }
                    }
                }
                if ti == 0 {
                    painter.text(
                        center,
                        egui::Align2::CENTER_CENTER,
                        "no Pt3 outputs yet — Play the tracker scene",
                        egui::FontId::proportional(12.0),
                        Color32::from_gray(120),
                    );
                }
            });
        if !open {
            self.show_viewport = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_maps_axes_sanely() {
        let c = Pos2::new(100.0, 100.0);
        // yaw 0, pitch 0: +x → right, +y → up (screen −y), +z → depth (no offset)
        let px = project([1.0, 0.0, 0.0], 0.0, 0.0, 10.0, c);
        assert!((px.x - 110.0).abs() < 1e-4 && (px.y - 100.0).abs() < 1e-4);
        let py = project([0.0, 1.0, 0.0], 0.0, 0.0, 10.0, c);
        assert!((py.x - 100.0).abs() < 1e-4 && (py.y - 90.0).abs() < 1e-4);
        let pz = project([0.0, 0.0, 1.0], 0.0, 0.0, 10.0, c);
        assert!((pz.x - 100.0).abs() < 1e-4 && (pz.y - 100.0).abs() < 1e-4);
        // yaw 90°: +z rotates into view (screen x)
        let pz2 = project([0.0, 0.0, 1.0], std::f32::consts::FRAC_PI_2, 0.0, 10.0, c);
        assert!((pz2.x - 110.0).abs() < 1e-3);
    }
}
