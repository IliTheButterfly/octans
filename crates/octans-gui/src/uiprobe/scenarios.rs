//! General GUI-bug scenarios — beyond "can I recreate scene X".
//!
//! Each scenario drives a real UI flow (build a scene, tick it, save/load it, enter/exit a
//! composite, delete+undo+redo, author a fresh composite) and asserts an **invariant** that must
//! hold. Invariant-based checks are reliable — no false positives from harness limitations — and
//! run as a broad sweep across *all* the built-in scenes, so a change that breaks any scene shows
//! up (unlike the per-case unit tests). A failing invariant is reported as a `scenario/…` gap.

use super::actions::Gap;
use super::Finding;
use crate::scene::SceneKind;
use crate::testkit::Harness;
use octans_core::{NodeId, TOMBSTONE_TYPE};

fn scenario_gap(target: impl Into<String>, reason: impl Into<String>) -> Finding {
    Finding::Gap(Gap {
        capability: "scenario".into(),
        target: target.into(),
        reason: reason.into(),
    })
}

/// The built-in scenes, by register name.
fn all_scenes() -> Vec<(&'static str, SceneKind)> {
    vec![
        ("blank", SceneKind::Blank),
        ("tracker", SceneKind::Tracker),
        ("diagnostics", SceneKind::Diagnostics),
        ("robustness", SceneKind::Robustness),
        ("strategy", SceneKind::Strategy),
        ("playground", SceneKind::Playground),
        ("branches", SceneKind::Branches),
        ("loops", SceneKind::Loops),
        ("fib", SceneKind::Fib),
    ]
}

/// Composite kinds the palette/zone UI can create (bare `switch` is intentionally absent).
const COMPOSITE_KINDS: &[&str] = &[
    "group",
    "map",
    "loop",
    "sim",
    "strategy",
    "branch_switch",
    "bool_switch",
];

fn live(h: &Harness) -> usize {
    h.app
        .graph
        .nodes()
        .filter(|(_, n)| n.node_type() != TOMBSTONE_TYPE)
        .count()
}

/// Run one tick if the scene compiles; return the fault messages (empty = clean). `None` if it
/// couldn't tick (no engine). Takes the engine out to sidestep the graph/engine borrow overlap.
fn tick_faults(h: &mut Harness) -> Option<Vec<String>> {
    if h.app.compile_error.is_some() {
        return None;
    }
    let mut engine = h.app.engine.take()?;
    let tick = engine.run_tick(&h.app.graph);
    h.app.engine = Some(engine);
    Some(
        tick.faults
            .iter()
            .map(|f| format!("node {}: {}", f.node.0, f.message))
            .collect(),
    )
}

/// Dispatch a scenario by name; each runs across the relevant scenes/kinds.
pub(crate) fn run_scenario(name: &str) -> Vec<Finding> {
    match name {
        // Every built-in scene must compile as-authored.
        "compiles" => all_scenes()
            .into_iter()
            .filter_map(|(n, k)| {
                let h = Harness::new(k);
                h.app
                    .compile_error
                    .clone()
                    .map(|e| scenario_gap(format!("compiles@{n}"), format!("compile_error: {e}")))
            })
            .collect(),

        // Every scene must run a tick without a node faulting (panicking).
        "ticks" => all_scenes()
            .into_iter()
            .flat_map(|(n, k)| {
                let mut h = Harness::new(k);
                match tick_faults(&mut h) {
                    Some(faults) if !faults.is_empty() => {
                        vec![scenario_gap(
                            format!("ticks@{n}"),
                            format!("tick faulted: {faults:?}"),
                        )]
                    }
                    _ => vec![],
                }
            })
            .collect(),

        // File→Save then File→Load must preserve the graph (node/edge/feedback counts).
        "roundtrip" => all_scenes()
            .into_iter()
            .flat_map(|(n, k)| roundtrip(n, k))
            .collect(),

        // Entering then exiting every composite must not break the scene.
        "enter_exit" => all_scenes()
            .into_iter()
            .flat_map(|(n, k)| enter_exit(n, k))
            .collect(),

        // Delete a node, undo (restored), redo (gone) — counts must round-trip.
        "undo_redo" => all_scenes()
            .into_iter()
            .filter(|(n, _)| *n != "blank")
            .flat_map(|(n, k)| undo_redo(n, k))
            .collect(),

        // Author each composite kind from scratch: create → compile → enter/edit/exit → save/load.
        "composite_lifecycle" => COMPOSITE_KINDS
            .iter()
            .flat_map(|k| composite_lifecycle(k))
            .collect(),

        _ => vec![scenario_gap(
            format!("unknown/{name}"),
            "unknown scenario name in the register",
        )],
    }
}

fn roundtrip(name: &str, kind: SceneKind) -> Vec<Finding> {
    let path = std::env::temp_dir().join(format!("octans_uiprobe_rt_scene_{name}.json"));
    let p = path.to_string_lossy().to_string();

    let mut a = Harness::new(kind);
    let before = (
        live(&a),
        a.app.graph.edges().count(),
        a.app.graph.feedbacks().count(),
    );
    a.app.graph_path = p.clone();
    a.app.save_graph();

    let mut b = Harness::new(SceneKind::Blank);
    b.app.graph_path = p.clone();
    b.app.load_graph();
    let after = (
        live(&b),
        b.app.graph.edges().count(),
        b.app.graph.feedbacks().count(),
    );
    let _ = std::fs::remove_file(&path);

    if before != after {
        vec![scenario_gap(
            format!("roundtrip@{name}"),
            format!(
                "save/load changed the graph — (nodes,edges,feedbacks) {before:?} → {after:?} (load: {:?})",
                b.app.io_status
            ),
        )]
    } else {
        vec![]
    }
}

fn enter_exit(name: &str, kind: SceneKind) -> Vec<Finding> {
    let mut h = Harness::new(kind);
    let mut out = Vec::new();
    let cids: Vec<usize> = h.app.composite_branches.keys().copied().collect();
    for cid in cids {
        let knd = h
            .app
            .composite_branches
            .get(&cid)
            .map(|c| c.kind.clone())
            .unwrap_or_default();
        h.app.enter_composite(cid);
        if h.app.edit_error.is_some() || h.app.edit_stack.is_empty() {
            out.push(scenario_gap(
                format!("enter_exit@{name}"),
                format!(
                    "entering composite {cid} ({knd}) failed: {:?}",
                    h.app.edit_error
                ),
            ));
            while !h.app.edit_stack.is_empty() {
                h.app.pop_level();
            }
            continue;
        }
        h.app.pop_level();
        if h.app.compile_error.is_some() {
            out.push(scenario_gap(
                format!("enter_exit@{name}"),
                format!(
                    "composite {cid} ({knd}) broke compile after enter→exit: {:?}",
                    h.app.compile_error
                ),
            ));
        }
    }
    out
}

fn undo_redo(name: &str, kind: SceneKind) -> Vec<Finding> {
    let mut h = Harness::new(kind);
    // Delete a plain node (skip composites — deleting a container is a heavier, separate flow).
    let target = h
        .app
        .graph
        .nodes()
        .find(|(id, n)| {
            n.node_type() != TOMBSTONE_TYPE && !h.app.composite_branches.contains_key(&id.0)
        })
        .map(|(id, _)| id.0);
    let Some(id) = target else {
        return vec![]; // nothing deletable (e.g. an all-composite scene)
    };

    let before = live(&h);
    h.app.selected = Some(NodeId(id));
    h.app.sel_set.clear();
    h.app.sel_set.insert(id);
    h.app.delete_selection();
    let after_del = live(&h);
    h.app.undo();
    let after_undo = live(&h);
    h.app.redo();
    let after_redo = live(&h);

    let mut out = Vec::new();
    if after_del >= before {
        out.push(scenario_gap(
            format!("undo_redo@{name}"),
            format!("delete removed nothing (live {before} → {after_del})"),
        ));
    }
    if after_undo != before {
        out.push(scenario_gap(
            format!("undo_redo@{name}"),
            format!("undo didn't restore (expected {before}, got {after_undo})"),
        ));
    }
    if after_redo != after_del {
        out.push(scenario_gap(
            format!("undo_redo@{name}"),
            format!("redo didn't re-delete (expected {after_del}, got {after_redo})"),
        ));
    }
    out
}

fn composite_lifecycle(kind: &str) -> Vec<Finding> {
    let tag = format!("composite_lifecycle/{kind}");
    let mut out = Vec::new();
    let mut h = Harness::new(SceneKind::Blank);

    h.app.add_blank_zone(kind);
    let Some(cid) = h.app.composite_branches.keys().copied().next() else {
        return vec![scenario_gap(tag, "add_blank_zone created no composite")];
    };
    if h.app.compile_error.is_some() {
        out.push(scenario_gap(
            tag.clone(),
            format!("a blank {kind} doesn't compile: {:?}", h.app.compile_error),
        ));
    }

    // Enter, add a node to the body, exit — the edit must persist and keep compiling.
    h.app.enter_composite(cid);
    if h.app.edit_error.is_some() || h.app.edit_stack.is_empty() {
        out.push(scenario_gap(
            tag.clone(),
            format!("can't enter a blank {kind}: {:?}", h.app.edit_error),
        ));
        while !h.app.edit_stack.is_empty() {
            h.app.pop_level();
        }
    } else {
        h.app.add_node_from_catalog("octans.math.value");
        h.app.pop_level();
        if h.app.compile_error.is_some() {
            out.push(scenario_gap(
                tag.clone(),
                format!(
                    "{kind} broke compile after editing its body: {:?}",
                    h.app.compile_error
                ),
            ));
        }
    }

    // Save/load — the composite must survive the round-trip.
    let path = std::env::temp_dir().join(format!("octans_uiprobe_comp_{kind}.json"));
    let p = path.to_string_lossy().to_string();
    h.app.graph_path = p.clone();
    h.app.save_graph();
    let mut b = Harness::new(SceneKind::Blank);
    b.app.graph_path = p.clone();
    b.app.load_graph();
    let survived = !b.app.composite_branches.is_empty();
    let _ = std::fs::remove_file(&path);
    if !survived {
        out.push(scenario_gap(
            tag,
            format!(
                "a {kind} composite is dropped on save/load (load: {:?})",
                b.app.io_status
            ),
        ));
    }

    out
}
