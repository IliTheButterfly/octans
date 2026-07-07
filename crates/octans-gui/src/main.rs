//! The only window-opening entry point. `cargo test`/`clippy` compile this but never run it, so
//! no display is needed in CI.

use octans_gui::{scene::SceneKind, OctansApp};

fn main() -> eframe::Result<()> {
    // Quiet by default (deps like winit/zbus are noisy); override with e.g. `RUST_LOG=debug`.
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,octans_gui=info"),
    )
    .init();
    log::info!("octans-gui starting");

    // OCTANS_SCENE picks the initial scene (pairs with OCTANS_SCREENSHOT to capture a specific
    // scene): blank, tracker, diagnostics, robustness, strategy, playground, branches, loops.
    let scene = match std::env::var("OCTANS_SCENE").as_deref() {
        Ok("blank") => SceneKind::Blank,
        Ok("diagnostics") => SceneKind::Diagnostics,
        Ok("robustness") => SceneKind::Robustness,
        Ok("strategy") => SceneKind::Strategy,
        Ok("playground") => SceneKind::Playground,
        Ok("branches") => SceneKind::Branches,
        Ok("loops") => SceneKind::Loops,
        Ok("fib") => SceneKind::Fib,
        Ok("examples") => SceneKind::Examples,
        _ => SceneKind::Tracker,
    };

    // In screenshot mode, open fullscreen so the capture fills the monitor (large + legible). The
    // host compositor is Hyprland (tiling), where a plain "maximized" window still tiles small, so
    // request true fullscreen. Normal runs use the default window.
    let mut native = eframe::NativeOptions::default();
    if std::env::var("OCTANS_SCREENSHOT").is_ok_and(|s| !s.is_empty()) {
        native.viewport = native.viewport.with_fullscreen(true);
    }

    eframe::run_native(
        "Octans — watch it run",
        native,
        Box::new(move |cc| Ok(Box::new(OctansApp::new(cc, scene)))),
    )
}
