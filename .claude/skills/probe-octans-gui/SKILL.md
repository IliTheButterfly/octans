---
name: probe-octans-gui
description: Hunt for octans-gui editor bugs and missing UI functions headlessly. Use when asked to find GUI bugs, test/probe/exercise the octans-gui editor, drive the UI, recreate scenes through the UI, or check what the node editor can't do that the engine API can. No display needed; opens no window.
---

Octans-gui is an egui node editor. This harness **drives the editor through UI-level actions
only** (add node, wire pins, set socket defaults, create structural constructs), tries to
recreate the built-in demo scenes, and **flags every step the UI has no path for** — the engine
API can do things the editor can't, and this catches them before you have to. It runs entirely in
a headless `egui::Context` (`crates/octans-gui/src/uiprobe/`, built on
`crates/octans-gui/src/testkit.rs`) — **no window is ever opened**.

The list of things-to-try is a **register** — data, separate from the harness code and this
skill — so you extend coverage by editing JSON, not code.

All paths below are relative to the repo root. The driver resolves the repo via
`git rev-parse --show-toplevel`, so it works from any directory.

## Run (agent path)

```bash
.claude/skills/probe-octans-gui/probe.sh report    # discover: print every finding + write JSON
.claude/skills/probe-octans-gui/probe.sh check     # regression gate: gaps must equal the baseline
.claude/skills/probe-octans-gui/probe.sh gaps       # just the GAP lines from a fresh run
.claude/skills/probe-octans-gui/probe.sh json       # pretty-print the last report
```

`report` prints a summary and writes machine-readable findings to `target/uiprobe-report.json`
(gaps, notes, panics, and `new_gaps` / `stale_baseline` vs the register). It never fails — use it
to see what's broken and to seed the baseline. A **gap** is a stable key `capability/target`, e.g.
`add_node/octans.diag.log_fmt`, `set_default/octans.image`, `structural/switch`.

Equivalent raw command (what the driver runs):

```bash
OCTANS_UIPROBE_MODE=report cargo test -p octans-gui uiprobe -- --nocapture
```

## The register — `crates/octans-gui/uiprobe_register.json` (edit this, not the code)

```json
{
  "scenes":     ["blank", "diagnostics", "playground"],
  "scenarios":  ["compiles", "ticks", "roundtrip", "enter_exit", "undo_redo", "composite_lifecycle"],
  "probes":     [ {"kind":"add_node","target":"octans.std.vec_const"},
                  {"kind":"set_default","ty":"octans.image"},
                  {"kind":"structural","target":"switch"},
                  {"kind":"round_trip","target":"octans.std.report"},
                  {"kind":"strategy_cases","cases":3} ],
  "known_gaps": [ "set_default/octans.image", "structural/switch", "scenario/roundtrip@strategy" ]
}
```

- **`scenes`** — plain-node scenes to recreate via the UI (by `SceneKind` name). Each node is added
  from the palette catalog, positioned, and each edge is wired by a real pin-drag; anything the UI
  can't produce becomes a gap. Keep this to plain scenes — composite scenes are covered far more
  reliably by `scenarios` (recreating a composite scene from scratch is noisy/fragile).
- **`scenarios`** — general GUI-bug checks that drive a real UI flow across *all* built-in scenes
  and assert an invariant (reliable — no false positives). Names: `compiles`, `ticks` (runs a tick,
  flags faults), `roundtrip` (File-save→load preserves the graph), `enter_exit` (every composite
  enters+exits without breaking compile), `undo_redo` (delete→undo→redo round-trips),
  `composite_lifecycle` (author each of the 7 composite kinds from scratch, edit, save/load). This
  is the broad tripwire — a change that breaks any scene shows up here. Add scenarios in
  `src/uiprobe/scenarios.rs` (`run_scenario`), then enable by name.
- **`probes`** — atomic capability checks. Kinds: `add_node` (in the palette catalog?),
  `set_default` (does this port type have a socket editor? only 9 scalar types do), `structural`
  (a button/zone to create this construct?), `round_trip` (add → save → load — does it survive?),
  and `strategy_cases` (build an N-case Strategy via the UI, editing each case body).
- **`known_gaps`** — the living baseline. `check` mode passes iff the gaps found **exactly equal**
  this set. A newly-found gap (regression, or a probe you just added) fails; a baseline gap that
  started working also fails ("remove it from `known_gaps`"). Add/remove probes freely, then run
  `report` and reconcile `known_gaps`.

## Workflow

1. `probe.sh report` → read the gaps. Each is a real editor limitation worth a look.
2. To confirm a finding is a *real* UI bug (not just a missing affordance), eyeball the scene with
   the companion skill: `run-octans`'s `.claude/skills/run-octans/driver.sh shot <scene>` renders
   it to a PNG (headless, via Xvfb).
3. Fix the editor, re-run `report`; when a gap disappears, delete it from `known_gaps`.
4. `probe.sh check` is the regression gate — wire it into CI alongside `cargo test`.

## Notable bugs it has found

- **`scenario/roundtrip@strategy`** — the strategy scene does **not** survive save→load: reloading
  its saved file fails with `TypeMismatch octans.track.px → octans.f64`. Map/diagnostics round-trip
  fine, so it's strategy-specific composite serialization — a real "save your work, reopen, it's
  broken" bug. (Baselined so `check` stays green; a genuine one to fix.)
- Palette/catalog gaps: `octans.diag.log_fmt`, `octans.core.switch` (and historically `vec_const`)
  are engine-addable but absent from the palette; non-scalar input defaults have no socket editor;
  no UI path to a bare `octans.core.switch`.
- The three `robustness` scenario findings are fixture limits (its `demo.*` nodes aren't registered,
  so they can't re-create on undo/load), not editor bugs — baselined.

## Scope & gotchas

- **Scene recreation (`scenes`) covers plain-node scenes** (blank/diagnostics/playground). Composite
  scenes (tracker/strategy/fib/branches/loops) are covered by the **scenario battery** instead
  (compiles/ticks/roundtrip/enter_exit/composite_lifecycle) — recreating a composite scene from
  scratch is fragile (capture leaves leftover nodes; container pins are tab-row offset), so the
  scenarios assert invariants on them rather than byte-reproducing them.
- **Fidelity:** the testkit renders only the canvas, so wiring/selection are true gestures, while
  add-node and default-editability are checked via the *same predicate the UI uses* (catalog
  membership; the `socket_val` scalar-type set in `inspector.rs`). A detected gap is therefore a
  real UI gap — but keep those predicates in sync if the inspector/catalog code changes
  (`actions.rs` `SOCKET_EDITABLE` / `STRUCTURAL_UI` have comments pointing at the source).
- A scene listing a node type that is neither catalogued nor a known composite (e.g. `robustness`'s
  test-only `demo.*` structs) will emit an `add_node` gap per such node — don't add those scenes.

## Test / build

```bash
cargo test -p octans-gui                # full suite incl. uiprobe (check mode by default)
cargo test -p octans-gui uiprobe -- --nocapture   # just this harness, verbose
```
