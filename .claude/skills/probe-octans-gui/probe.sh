#!/usr/bin/env bash
# Driver for the octans-gui UI bug-hunting harness (crates/octans-gui/src/uiprobe/).
# Runs the headless `uiprobe` test — NO window is opened, no display needed.
#
# Usage:
#   probe.sh report    discover gaps: print every finding, write JSON, never fail (use to seed baseline)
#   probe.sh check     regression gate (default): pass iff gaps == known_gaps in the register
#   probe.sh json      print the last report JSON (pretty)
#   probe.sh gaps      print just the gap lines from a fresh report run
set -euo pipefail

REPO="$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
REPORT="$REPO/target/uiprobe-report.json"
REGISTER="$REPO/crates/octans-gui/uiprobe_register.json"

run() { # $1 = mode
  OCTANS_UIPROBE_MODE="$1" OCTANS_UIPROBE_REPORT="$REPORT" \
    cargo test -p octans-gui uiprobe -- --nocapture 2>&1
}

show_json() {
  if command -v jq >/dev/null; then jq . "$REPORT"; else cat "$REPORT"; fi
}

case "${1:-check}" in
  report)
    echo "register: $REGISTER" >&2
    run report | sed -n '/=== octans-gui UI probe/,/report →/p'
    echo; echo "full report → $REPORT" >&2 ;;
  check)
    # exit code reflects the regression gate; findings still print via --nocapture
    run check | sed -n '/=== octans-gui UI probe/,/report →/p;/test result/p' ;;
  json)
    [ -f "$REPORT" ] || { echo "no report yet — run: probe.sh report" >&2; exit 1; }
    show_json ;;
  gaps)
    run report | grep -E '^\s+GAP ' || echo "(no gaps found)" ;;
  *)
    echo "unknown command: $1" >&2; sed -n '2,13p' "${BASH_SOURCE[0]}"; exit 2 ;;
esac
