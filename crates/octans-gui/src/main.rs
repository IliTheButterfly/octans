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
        _ => SceneKind::Tracker,
    };

    eframe::run_native(
        "Octans — watch it run",
        eframe::NativeOptions::default(),
        Box::new(move |cc| Ok(Box::new(OctansApp::new(cc, scene)))),
    )
}
