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
  "scenes":  ["blank", "diagnostics", "playground"],
  "probes":  [ {"kind":"add_node","target":"octans.std.vec_const"},
               {"kind":"set_default","ty":"octans.image"},
               {"kind":"structural","target":"switch"} ],
  "known_gaps": [ "add_node/octans.std.vec_const", "set_default/octans.image", "structural/switch" ]
}
```

- **`scenes`** — built-in scenes to recreate via the UI (by `SceneKind` name: `blank`,
  `diagnostics`, `playground`, and later `tracker`/`strategy`/`branches`/`loops`/`fib`). Each node
  is added from the palette catalog, positioned, and each edge is wired by a real pin-drag; any
  node/edge the UI can't produce becomes a gap.
- **`probes`** — atomic capability checks. Four kinds: `add_node` (is the type in the palette
  catalog?), `set_default` (does this port type have a socket editor? only the 9 scalar types do),
  `structural` (is there a button/zone to create this construct?), and `round_trip` (add the type,
  File→Save, File→Load — does it survive, or get dropped for lack of a serde factory?).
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

## What it currently finds (v1 baseline)

`octans.diag.log_fmt`, `octans.std.vec_const`, `octans.core.switch` are addable via the engine API
but **absent from the palette catalog**; input-default socket editors exist only for the 9 scalar
types (so `octans.image`/vector/string have none); there's no UI path to a bare `octans.core.switch`;
and `octans.std.report` **is** in the palette but has no serde factory, so a saved graph containing
it loses the node on load (a `round_trip` gap — an actual data-loss bug, not just a missing button).

## Scope & gotchas

- **v1 covers plain-node scenes** (blank/diagnostics/playground) + the atomic probe list. Composite
  scenes (tracker/strategy/fib/branches/loops) contain Map/Loop/Strategy/BranchSwitch nodes, which
  the harness **notes as unprobed** rather than recreating (their bodies aren't in the graph spec,
  and container pins are offset by a tab row). Extending to them is future work in
  `crates/octans-gui/src/uiprobe/probe.rs`.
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
