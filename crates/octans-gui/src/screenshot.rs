//! Dev/CI screenshot capture. Set `OCTANS_SCREENSHOT=<path.png>` and the app renders a few frames
//! (so layout + the first tick settle), grabs the eframe framebuffer via `ViewportCommand::
//! Screenshot`, writes a PNG, and closes. Lets us capture the GUI without a compositor screenshot
//! tool (Hyprland here has no `grim`), and verify visual changes.

use crate::OctansApp;
use eframe::egui;
use std::io::BufWriter;

pub(crate) struct Screenshot {
    pub path: String,
    pub frame: u32,
    /// Optional forced camera zoom (`OCTANS_ZOOM`), applied once — lets us verify that on-canvas
    /// value widgets scale with zoom.
    pub zoom: Option<f32>,
}

impl Screenshot {
    /// `Some` when `OCTANS_SCREENSHOT` names an output path.
    pub fn from_env() -> Option<Self> {
        std::env::var("OCTANS_SCREENSHOT")
            .ok()
            .filter(|s| !s.is_empty())
            .map(|path| Self {
                path,
                frame: 0,
                zoom: std::env::var("OCTANS_ZOOM")
                    .ok()
                    .and_then(|s| s.parse().ok()),
            })
    }
}

impl OctansApp {
    /// Screenshot state machine, run once per frame: wait for a few frames, request the capture,
    /// then on the reply write the PNG and close the window.
    pub(crate) fn tick_screenshot(&mut self, ctx: &egui::Context) {
        let Some(sc) = self.screenshot.as_mut() else {
            return;
        };
        ctx.request_repaint(); // keep frames flowing until we've captured
        sc.frame += 1;
        if sc.frame == 1 {
            if let Some(z) = sc.zoom {
                // Zoom about the current top-left so the near-origin scene stays on screen.
                self.camera.zoom = z;
            }
        }
        if sc.frame == 12 {
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = shot {
            save_png(&sc.path, &image);
            eprintln!("octans: wrote screenshot → {}", sc.path);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

fn save_png(path: &str, img: &egui::ColorImage) {
    let [w, h] = img.size;
    let mut buf = Vec::with_capacity(w * h * 4);
    for px in &img.pixels {
        buf.extend_from_slice(&px.to_array());
    }
    let Ok(file) = std::fs::File::create(path) else {
        eprintln!("octans: can't create {path}");
        return;
    };
    let mut enc = png::Encoder::new(BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    match enc.write_header() {
        Ok(mut wr) => {
            let _ = wr.write_image_data(&buf);
        }
        Err(e) => eprintln!("octans: png encode failed: {e}"),
    }
}
