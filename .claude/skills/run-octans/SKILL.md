---
name: run-octans
description: Build, run, screenshot, and drive Octans and its node-graph editor (octans-gui). Use when asked to run/start/launch Octans, take a screenshot of the editor, drive its UI, verify a GUI or engine change works, or run its tests headlessly.
---

Octans is a Rust node-graph engine (`octans-core`) plus an egui/eframe editor (`octans-gui`).
The **only interactive surface is the GUI**, and it ships a built-in capture mode
(`OCTANS_SCREENSHOT`) that renders a few frames and writes a PNG. Drive it headlessly with
[.claude/skills/run-octans/driver.sh](driver.sh), which wraps that mode in **Xvfb + software GL**
so it renders on a virtual display and **never opens a window on the user's real screen**.

All paths below are relative to the repo root (`octans/`).

> ⚠️ **Do not run `cargo run -p octans-gui` directly here.** This box is a distrobox with a *real*
> host display (`DISPLAY`/`WAYLAND_DISPLAY` are set). A bare launch opens a **fullscreen** window on
> the user's actual screen. Always drive through `driver.sh` (Xvfb), or ask the user first.

## Prerequisites

Rust toolchain (already present: `cargo 1.90`). For headless screenshots you need Xvfb + a mesa
software GL stack (llvmpipe). The exact install that worked here (Arch):

```bash
sudo pacman -Sy --noconfirm xorg-server-xvfb   # provides Xvfb + xvfb-run
# Debian/Ubuntu equivalent: sudo apt-get install -y xvfb libgl1-mesa-dri
```

No GPU is required — `driver.sh` sets `LIBGL_ALWAYS_SOFTWARE=1`.

## Build

```bash
cargo build -p octans-gui       # or: .claude/skills/run-octans/driver.sh build
```

## Run (agent path) — screenshot the editor

```bash
.claude/skills/run-octans/driver.sh shot tracker /tmp/octans.png   # capture one scene → PNG
.claude/skills/run-octans/driver.sh all /tmp/shots                  # capture every scene
.claude/skills/run-octans/driver.sh scenes                         # list scene names
```

It prints the PNG path on stdout. **Look at the PNG** — a good frame shows the toolbar
(Play/Step/Stop, scene dropdown), the "Parallel schedule" panel, the canvas with nodes + a minimap,
the properties/profiler panel, and `N nodes · M wires · … ready` in the status bar.

| command | what it does |
|---|---|
| `driver.sh shot [scene] [out.png] [zoom]` | capture one scene (default `tracker`, out `octans-<scene>.png`) |
| `driver.sh all [out_dir]` | capture all 9 scenes into a dir |
| `driver.sh test` | run the headless UI + logic tests (no display) |
| `driver.sh scenes` / `build` | list scenes / build the binary |

Scenes: `blank tracker diagnostics robustness strategy playground branches loops fib`.
`OCTANS_ZOOM` (3rd arg) forces canvas zoom — useful because the Xvfb window is fixed at 800×600
(no window manager honors fullscreen), so scenes with spread-out nodes benefit from zooming in.

## Driving *interactions* (clicks / drags / keys)

Screenshots are static — they can't catch a drag that steals a gesture or a shortcut that never
fires. That's what [crates/octans-gui/src/testkit.rs](../../../crates/octans-gui/src/testkit.rs) is
for: a `#[cfg(test)]` harness that feeds synthetic pointer/key/clipboard events through a real
`egui::Context` running the actual `OctansApp` input pipeline, across frames. **Add an interaction
test there for any input/routing change** and run it headlessly (no display):

```bash
cargo test -p octans-gui        # 164 lib tests incl. 46 testkit interaction tests + tests/edit.rs
```

## Test (full engine)

```bash
cargo test --workspace                                     # full suite
cargo clippy --workspace --all-targets -- -D warnings      # CI gate
cargo fmt --all -- --check
```

## Gotchas

- **`WAYLAND_DISPLAY` must be unset when running under Xvfb.** eframe is built with both `wayland`
  and `x11`; if `WAYLAND_DISPLAY` is set it connects to the *host* compositor → a real window on the
  user's screen. `driver.sh` runs the binary under `env -u WAYLAND_DISPLAY`.
- **Xvfb window is 800×600, not fullscreen.** The app requests fullscreen only in screenshot mode,
  but Xvfb has no WM to honor it, so the framebuffer is the default 800×600. Use `OCTANS_ZOOM` to
  frame content instead of relying on window size.
- **AccessKit is intentionally disabled** in the eframe features — its cold-bus D-Bus connect can
  hang the first frame. Don't re-add the `accesskit` feature.
- **The screenshot state machine waits 12 frames** (`screenshot.rs`) before capturing so layout +
  the first tick settle; a capture reflects **tick 0**, not a running animation.

## Troubleshooting

- **`octans: wrote screenshot →` never prints / empty PNG**: GL context failed. Confirm
  `LIBGL_ALWAYS_SOFTWARE=1` (driver sets it) and that mesa's swrast/llvmpipe is installed.
- **`xvfb-run not found`**: install `xorg-server-xvfb` (see Prerequisites).
- **Harmless Xvfb warnings** (`error setting XSETTINGS`, `XRandR … 0mm … certifiably insane`):
  ignore — the driver filters them.
