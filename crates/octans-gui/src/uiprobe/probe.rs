//! The probe drivers: recreate a built-in scene through UI actions, and run atomic capability
//! probes. Both emit [`Finding`]s.

use super::actions::{
    catalog_has, Gap, UiActions, COMPOSITE_TYPES, SOCKET_EDITABLE, STRUCTURAL_UI,
};
use super::register::Probe;
use super::Finding;
use crate::scene::SceneKind;
use crate::testkit::Harness;
use eframe::egui::pos2;
use octans_core::{NodeId, TOMBSTONE_TYPE};

/// Map a register scene name to its `SceneKind`.
pub(crate) fn scene_kind(name: &str) -> Option<SceneKind> {
    Some(match name {
        "blank" => SceneKind::Blank,
        "tracker" => SceneKind::Tracker,
        "diagnostics" => SceneKind::Diagnostics,
        "robustness" => SceneKind::Robustness,
        "strategy" => SceneKind::Strategy,
        "playground" => SceneKind::Playground,
        "branches" => SceneKind::Branches,
        "loops" => SceneKind::Loops,
        "fib" => SceneKind::Fib,
        _ => return None,
    })
}

/// Run one atomic capability probe.
pub(crate) fn run_probe(probe: &Probe) -> Vec<Finding> {
    match probe {
        Probe::AddNode { target } => {
            // A fresh blank app carries the real palette catalog.
            let h = Harness::new(SceneKind::Blank);
            if catalog_has(&h, target) {
                vec![]
            } else {
                let reason = if COMPOSITE_TYPES.contains(&target.as_str()) {
                    "composite — only creatable via a zone/capture button, not the add-menu"
                } else {
                    "not in the palette/add-menu catalog"
                };
                vec![Finding::Gap(Gap {
                    capability: "add_node".into(),
                    target: target.clone(),
                    reason: reason.into(),
                })]
            }
        }
        Probe::SetDefault { ty } => {
            if SOCKET_EDITABLE.contains(&ty.as_str()) {
                vec![]
            } else {
                vec![Finding::Gap(Gap {
                    capability: "set_default".into(),
                    target: ty.clone(),
                    reason: "no socket editor for this port type (only 9 scalar types)".into(),
                })]
            }
        }
        Probe::Structural { target } => {
            if STRUCTURAL_UI.contains(&target.as_str()) {
                vec![]
            } else {
                vec![Finding::Gap(Gap {
                    capability: "structural".into(),
                    target: target.clone(),
                    reason: "no palette button / zone to create this construct".into(),
                })]
            }
        }
        Probe::RoundTrip { target } => {
            // Add it on a blank canvas, File→Save, then File→Load into a fresh blank canvas — does
            // it survive? A node the palette can add but that has no serde factory is silently
            // dropped on load (e.g. `octans.std.report`).
            let mut a = Harness::new(SceneKind::Blank);
            if a.app.catalog.get(target).is_none() {
                // Can't even add it — that's an add_node gap; report under that key to dedupe.
                return vec![Finding::Gap(Gap {
                    capability: "add_node".into(),
                    target: target.clone(),
                    reason: "not in the palette/add-menu catalog".into(),
                })];
            }
            let path = std::env::temp_dir().join(format!(
                "octans_uiprobe_rt_{}.json",
                target.replace('.', "_")
            ));
            let p = path.to_string_lossy().to_string();
            a.app.add_node_from_catalog(target);
            a.app.graph_path = p.clone();
            a.app.save_graph();

            let mut b = Harness::new(SceneKind::Blank);
            b.app.graph_path = p.clone();
            b.app.load_graph();
            let survived = b
                .app
                .graph
                .nodes()
                .any(|(_, n)| n.node_type() != TOMBSTONE_TYPE);
            let _ = std::fs::remove_file(&path);

            if survived {
                vec![]
            } else {
                vec![Finding::Gap(Gap {
                    capability: "round_trip".into(),
                    target: target.clone(),
                    reason: "added from the palette but dropped on save/load (no serde factory)"
                        .into(),
                })]
            }
        }
        Probe::StrategyCases { cases } => run_strategy_cases(*cases),
    }
}

/// Build a Strategy through the UI, grow it to `cases` cases, and edit each — the "N fib cases in a
/// strategy" scenario. Every step is a real UI action (the same methods the palette/props buttons
/// call); any that can't be done becomes a gap `strategy_cases/<step>`. A clean run emits a Note.
fn run_strategy_cases(cases: usize) -> Vec<Finding> {
    fn gap(target: &str, reason: String) -> Finding {
        Finding::Gap(Gap {
            capability: "strategy_cases".into(),
            target: target.into(),
            reason,
        })
    }
    let mut findings = Vec::new();
    let mut h = Harness::new(SceneKind::Blank);

    // 1. Create a strategy zone (the palette "⚖ strategy" button → add_blank_zone). Starts at 2.
    h.app.add_blank_zone("strategy");
    let Some(cid) = h
        .app
        .composite_branches
        .iter()
        .find(|(_, i)| i.kind == "strategy")
        .map(|(id, _)| *id)
    else {
        findings.push(gap("create", "no UI path created a strategy zone".into()));
        return findings;
    };

    // 2. Grow to `cases` via the "➕ add case" action.
    while h.app.composite_branches[&cid].branches.len() < cases {
        let before = h.app.composite_branches[&cid].branches.len();
        h.app.selected = Some(NodeId(cid));
        if !h.app.add_composite_case(cid) {
            findings.push(gap(
                &format!("add_case@{before}"),
                format!(
                    "UI couldn't append case #{} ({:?})",
                    before + 1,
                    h.app.edit_error
                ),
            ));
            return findings;
        }
    }

    // 3. Enter each case, add a fib-step node (a Math) in its body, exit.
    let n = h.app.composite_branches[&cid].branches.len();
    for i in 0..n {
        h.app.branch_tab_of.insert(cid, i);
        h.app.enter_composite(cid);
        if h.app.edit_stack.is_empty() {
            findings.push(gap(
                &format!("enter_case@{i}"),
                "UI couldn't open the case body for editing".into(),
            ));
            continue;
        }
        let mut ua = UiActions { h: &mut h };
        if let Err(g) = ua.try_add("octans.math.math") {
            findings.push(Finding::Gap(g));
        }
        h.app.pop_level();
    }

    // 4. The strategy has `cases` cases and still compiles.
    let got = h.app.composite_branches[&cid].branches.len();
    if got != cases {
        findings.push(gap(
            "case_count",
            format!("wanted {cases} cases, ended with {got}"),
        ));
    }
    if let Some(e) = h.app.compile_error.clone() {
        findings.push(gap(
            "compiles",
            format!("a {cases}-case strategy didn't compile: {e:?}"),
        ));
    }
    if findings.is_empty() {
        findings.push(Finding::Note {
            scene: format!("strategy×{cases}"),
            detail: format!("built a {cases}-case strategy via the UI and edited each case body"),
        });
    }
    findings
}

/// Recreate `kind`'s reference graph using only UI actions and report every step the UI can't do.
///
/// v1 handles plain-node scenes: it adds each node (in order, on a Blank canvas so `NodeId`s align
/// with the reference), positions them on a grid, drags each edge, and checks each socket default's
/// editability. Composite nodes are noted as unprobed (deferred); a scene containing an uncatalogued
/// non-composite node type (e.g. `robustness`'s local demo structs) is skipped as un-recreatable.
pub(crate) fn recreate_scene(name: &str, kind: SceneKind) -> Vec<Finding> {
    let mut findings = Vec::new();
    let reference = kind.build();
    let spec = reference.graph.to_spec();

    let mut h = Harness::new(SceneKind::Blank);
    // reference index -> recreated NodeId (None if the add gapped or the node is a composite).
    let mut map: Vec<Option<NodeId>> = Vec::with_capacity(spec.nodes.len());

    // 1. Add nodes in reference order.
    for ns in &spec.nodes {
        if COMPOSITE_TYPES.contains(&ns.type_id.as_str()) {
            findings.push(Finding::Note {
                scene: name.into(),
                detail: format!(
                    "unprobed composite `{}` (v1 covers plain nodes)",
                    ns.type_id
                ),
            });
            map.push(None);
            continue;
        }
        let mut ua = UiActions { h: &mut h };
        match ua.try_add(&ns.type_id) {
            Ok(id) => map.push(Some(id)),
            Err(g) => {
                findings.push(Finding::Gap(g));
                map.push(None);
            }
        }
    }

    // 2. Position added nodes so pins are on-screen and unambiguous.
    place_grid(&mut h, &map);

    // 3. Wire each edge whose endpoints were both added (an endpoint that gapped is expected-absent).
    for e in &spec.edges {
        let (Some(from), Some(to)) = (map[e.from], map[e.to]) else {
            continue;
        };
        let mut ua = UiActions { h: &mut h };
        if let Err(g) = ua.try_wire(from, &e.from_port, to, &e.to_port) {
            findings.push(Finding::Gap(g));
        }
    }

    // 4. Check each socket default's editability (plain v1 scenes have none, but be honest if they do).
    for d in &spec.defaults {
        let Some(node) = map[d.node] else { continue };
        let ty = h.app.graph.node(node).and_then(|n| {
            n.inputs()
                .into_iter()
                .find(|p| p.name == d.port)
                .map(|p| p.ty.id)
        });
        if let Some(ty) = ty {
            if !SOCKET_EDITABLE.contains(&ty) {
                findings.push(Finding::Gap(Gap {
                    capability: "set_default".into(),
                    target: ty.to_string(),
                    reason: format!("port `{}` default has no socket editor", d.port),
                }));
            }
        }
    }

    findings
}

/// Lay added nodes out on a grid (world coords ≈ screen at the default camera), well-spaced so the
/// nearest-pin search can't confuse neighbours. Uses the same `manual_pos` + `relayout` recipe as
/// the passing `drag_output_pin_to_input_connects` test.
fn place_grid(h: &mut Harness, map: &[Option<NodeId>]) {
    const COLS: usize = 4;
    const DX: f32 = 270.0;
    const DY: f32 = 170.0;
    const X0: f32 = 60.0;
    const Y0: f32 = 90.0;
    for (k, id) in map.iter().flatten().enumerate() {
        let c = (k % COLS) as f32;
        let r = (k / COLS) as f32;
        h.app
            .manual_pos
            .insert(id.0, pos2(X0 + c * DX, Y0 + r * DY));
    }
    h.app.relayout();
    h.frame();
    h.frame();
}
