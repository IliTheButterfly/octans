//! Blender-flavored dark theme for the whole app + a dotted-grid canvas background.
//!
//! Applied once (guarded by `themed`) at the top of `update()`. Colours and rounding follow
//! Blender's node editor: near-black canvas, dark-grey panels/widgets, a blue accent for active
//! elements, generous rounding on widgets, and a dotted grid on the canvas.

use eframe::egui::{self, Color32, CornerRadius, Stroke};

/// The blue Blender uses for active/selected widgets.
pub(crate) const ACCENT: Color32 = Color32::from_rgb(71, 114, 179);

/// Install the Blender-like visuals into the egui context.
pub(crate) fn apply(ctx: &egui::Context) {
    let mut v = egui::Visuals::dark();
    v.override_text_color = Some(Color32::from_gray(210));
    v.panel_fill = Color32::from_gray(38);
    v.window_fill = Color32::from_gray(44);
    v.window_stroke = Stroke::new(1.0, Color32::from_gray(24));
    v.extreme_bg_color = Color32::from_gray(22); // text-edit / slider troughs
    v.faint_bg_color = Color32::from_gray(48);
    v.selection.bg_fill = ACCENT.linear_multiply(0.55);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(6);
    v.menu_corner_radius = CornerRadius::same(5);

    let r = CornerRadius::same(4);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = Color32::from_gray(38);
    w.noninteractive.corner_radius = r;
    w.inactive.bg_fill = Color32::from_gray(58);
    w.inactive.weak_bg_fill = Color32::from_gray(58);
    w.inactive.corner_radius = r;
    w.hovered.bg_fill = Color32::from_gray(72);
    w.hovered.weak_bg_fill = Color32::from_gray(72);
    w.hovered.corner_radius = r;
    w.hovered.bg_stroke = Stroke::new(1.0, Color32::from_gray(90));
    w.active.bg_fill = ACCENT;
    w.active.weak_bg_fill = ACCENT;
    w.active.corner_radius = r;
    ctx.set_visuals(v);

    // A touch more breathing room between widgets, Blender-ish.
    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 5.0);
    style.spacing.button_padding = egui::vec2(6.0, 3.0);
    ctx.set_style(style);
}

/// Paint Blender's dotted grid over the canvas: minor dots every `step` world units, brighter
/// dots every 5th. `origin` is the canvas top-left; `pan`/`zoom` are the camera.
pub(crate) fn grid(
    painter: &egui::Painter,
    rect: egui::Rect,
    origin: egui::Pos2,
    pan: egui::Vec2,
    zoom: f32,
) {
    let step = 32.0 * zoom;
    if step < 6.0 {
        return; // too dense to be useful when zoomed far out
    }
    // world (0,0) in screen space, then modulo to find the first grid line in view.
    let base = origin + pan;
    let start_x = rect.left() - ((rect.left() - base.x).rem_euclid(step));
    let start_y = rect.top() - ((rect.top() - base.y).rem_euclid(step));
    let minor = Color32::from_gray(30);
    let major = Color32::from_gray(46);
    let mut gx = start_x;
    while gx <= rect.right() {
        let col = (((gx - base.x) / step).round() as i64).rem_euclid(5) == 0;
        let mut gy = start_y;
        while gy <= rect.bottom() {
            let cy = (((gy - base.y) / step).round() as i64).rem_euclid(5) == 0;
            let r = if col && cy { 1.4 } else { 1.0 };
            painter.circle_filled(egui::pos2(gx, gy), r, if col && cy { major } else { minor });
            gy += step;
        }
        gx += step;
    }
}
