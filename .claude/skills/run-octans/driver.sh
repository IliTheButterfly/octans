#!/usr/bin/env bash
# Octans headless driver — build + drive the octans-gui editor without touching a real display.
#
# The GUI (crates/octans-gui) is an egui/eframe app. It has a built-in capture mode: when
# OCTANS_SCREENSHOT names a path, the app renders ~12 frames (layout + first tick settle),
# grabs the framebuffer, writes a PNG, and closes. This script wraps that in xvfb + software GL
# so it renders on a VIRTUAL X display — it never opens a window on the user's real screen.
#
# Usage:
#   driver.sh shot [scene] [out.png] [zoom]   capture one scene to a PNG (default: tracker)
#   driver.sh all [out_dir]                    capture every scene into out_dir
#   driver.sh test                             run the headless UI + logic tests (no display)
#   driver.sh scenes                           list scene names
#   driver.sh build                            build the octans-gui binary
#
# Scenes: blank tracker diagnostics robustness strategy playground branches loops fib
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)"   # .claude/skills/run-octans -> repo root
BIN="$REPO/target/debug/octans-gui"
SCENES=(blank tracker diagnostics robustness strategy playground branches loops fib)

need_xvfb() {
  command -v xvfb-run >/dev/null || {
    echo "xvfb-run not found. Install it (Arch: sudo pacman -S --noconfirm xorg-server-xvfb;" \
         "Debian/Ubuntu: sudo apt-get install -y xvfb)." >&2
    exit 1
  }
}

build() {
  echo "building octans-gui..." >&2
  ( cd "$REPO" && cargo build -p octans-gui )
}

ensure_bin() { [ -x "$BIN" ] || build; }

# Render one scene headlessly. WAYLAND_DISPLAY is unset so eframe (built with both wayland+x11)
# can't reach the host compositor; LIBGL_ALWAYS_SOFTWARE forces llvmpipe (no real GPU needed).
shot() {
  local scene="${1:-tracker}" out="${2:-$REPO/octans-$1.png}" zoom="${3:-}"
  [ "${2:-}" ] || out="$REPO/octans-${scene}.png"
  need_xvfb; ensure_bin
  echo "capturing scene '$scene' -> $out" >&2
  timeout 120 env -u WAYLAND_DISPLAY \
    LIBGL_ALWAYS_SOFTWARE=1 \
    OCTANS_SCREENSHOT="$out" \
    OCTANS_SCENE="$scene" \
    ${zoom:+OCTANS_ZOOM="$zoom"} \
    xvfb-run -a -s "-screen 0 1600x1000x24" "$BIN" 2>&1 | grep -vE 'XSETTINGS|randr|certifiably' || true
  [ -s "$out" ] || { echo "FAILED: no PNG written to $out" >&2; exit 1; }
  echo "$out"
}

case "${1:-shot}" in
  shot)   shift; shot "${1:-tracker}" "${2:-}" "${3:-}" ;;
  all)    shift; d="${1:-$REPO}"; mkdir -p "$d"; for s in "${SCENES[@]}"; do shot "$s" "$d/octans-$s.png"; done ;;
  test)   ( cd "$REPO" && cargo test -p octans-gui ) ;;   # runs the 46 testkit interaction tests + logic; no display
  scenes) printf '%s\n' "${SCENES[@]}" ;;
  build)  build ;;
  *)      echo "unknown command: $1" >&2; sed -n '2,20p' "${BASH_SOURCE[0]}"; exit 2 ;;
esac
