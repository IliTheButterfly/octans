//! **UI bug-hunting harness.** Drives the editor through UI-level actions only, tries to recreate
//! known-good graphs (the built-in scenes), and flags every step the UI has no path for — the
//! engine API can do things the editor can't, and this catches them before a human does.
//!
//! - What to try lives in the **register** (`uiprobe_register.json`), decoupled from this code.
//! - The single test [`uiprobe_run`] runs every scene + atomic probe headlessly (no display).
//! - Modes (`OCTANS_UIPROBE_MODE`): `report` prints/writes all findings and never fails (use it to
//!   discover gaps and seed the baseline); `check` (default) passes iff the gaps found exactly
//!   match `known_gaps` — so a new gap (regression) or a baseline gap that started working fails.
//!
//! See `.claude/skills/probe-octans-gui/` for the driver and how to extend the register.

mod actions;
mod probe;
mod register;
mod scenarios;

use actions::Gap;
use register::Register;
use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Something the run turned up.
enum Finding {
    /// A capability the UI lacks.
    Gap(Gap),
    /// Informational (a deferred composite, a skipped scene).
    Note { scene: String, detail: String },
    /// A probe panicked — the harness itself broke on this input.
    Panic { location: String, message: String },
}

fn load_register() -> Register {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/uiprobe_register.json");
    match std::fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s)
            .unwrap_or_else(|e| panic!("uiprobe_register.json is malformed: {e}")),
        // No register yet → empty (report mode will still run nothing; seed the file from a report).
        Err(_) => Register::default(),
    }
}

/// Run every probe and scene, isolating panics so one bad input becomes a finding, not an abort.
fn run_all(reg: &Register) -> Vec<Finding> {
    let mut findings = Vec::new();

    for (i, p) in reg.probes.iter().enumerate() {
        match catch_unwind(AssertUnwindSafe(|| probe::run_probe(p))) {
            Ok(mut fs) => findings.append(&mut fs),
            Err(e) => findings.push(Finding::Panic {
                location: format!("probe[{i}]"),
                message: panic_msg(&e),
            }),
        }
    }

    for name in &reg.scenes {
        let Some(kind) = probe::scene_kind(name) else {
            findings.push(Finding::Note {
                scene: name.clone(),
                detail: "unknown scene name in register".into(),
            });
            continue;
        };
        match catch_unwind(AssertUnwindSafe(|| probe::recreate_scene(name, kind))) {
            Ok(mut fs) => findings.append(&mut fs),
            Err(e) => findings.push(Finding::Panic {
                location: format!("scene:{name}"),
                message: panic_msg(&e),
            }),
        }
    }

    for name in &reg.scenarios {
        match catch_unwind(AssertUnwindSafe(|| scenarios::run_scenario(name))) {
            Ok(mut fs) => findings.append(&mut fs),
            Err(e) => findings.push(Finding::Panic {
                location: format!("scenario:{name}"),
                message: panic_msg(&e),
            }),
        }
    }

    findings
}

fn panic_msg(e: &(dyn std::any::Any + Send)) -> String {
    e.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| e.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic>".into())
}

fn gap_keys(findings: &[Finding]) -> BTreeSet<String> {
    findings
        .iter()
        .filter_map(|f| match f {
            Finding::Gap(g) => Some(g.key()),
            _ => None,
        })
        .collect()
}

fn print_summary(findings: &[Finding], new: &[String], stale: &[String]) {
    eprintln!("\n=== octans-gui UI probe ===");
    for f in findings {
        match f {
            Finding::Gap(g) => eprintln!("  GAP  {:<28} {}", g.key(), g.reason),
            Finding::Note { scene, detail } => eprintln!("  note [{scene}] {detail}"),
            Finding::Panic { location, message } => eprintln!("  PANIC [{location}] {message}"),
        }
    }
    let gaps = findings
        .iter()
        .filter(|f| matches!(f, Finding::Gap(_)))
        .count();
    let panics = findings
        .iter()
        .filter(|f| matches!(f, Finding::Panic { .. }))
        .count();
    eprintln!("  ---");
    eprintln!("  {gaps} gap(s), {panics} panic(s)");
    if !new.is_empty() {
        eprintln!("  NEW gaps (not in known_gaps): {new:?}");
    }
    if !stale.is_empty() {
        eprintln!("  baseline gaps that now WORK (remove from known_gaps): {stale:?}");
    }
    eprintln!();
}

/// Write the full findings as JSON so the driver / an agent can parse them.
fn write_report(
    findings: &[Finding],
    reg: &Register,
    mode: &str,
    new: &[String],
    stale: &[String],
) {
    let gaps: Vec<_> = findings
        .iter()
        .filter_map(|f| match f {
            Finding::Gap(g) => Some(serde_json::json!({
                "key": g.key(), "capability": g.capability, "target": g.target, "reason": g.reason,
            })),
            _ => None,
        })
        .collect();
    let notes: Vec<_> = findings
        .iter()
        .filter_map(|f| match f {
            Finding::Note { scene, detail } => {
                Some(serde_json::json!({"scene": scene, "detail": detail}))
            }
            _ => None,
        })
        .collect();
    let panics: Vec<_> = findings
        .iter()
        .filter_map(|f| match f {
            Finding::Panic { location, message } => {
                Some(serde_json::json!({"location": location, "message": message}))
            }
            _ => None,
        })
        .collect();
    let report = serde_json::json!({
        "mode": mode,
        "gaps": gaps,
        "notes": notes,
        "panics": panics,
        "known_gaps": reg.known_gaps,
        "new_gaps": new,
        "stale_baseline": stale,
    });

    let path = std::env::var("OCTANS_UIPROBE_REPORT").unwrap_or_else(|_| {
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/uiprobe-report.json"
        )
        .into()
    });
    match serde_json::to_string_pretty(&report) {
        Ok(s) => {
            if std::fs::write(&path, s).is_ok() {
                eprintln!("  report → {path}");
            }
        }
        Err(e) => eprintln!("  (report encode failed: {e})"),
    }
}

#[test]
fn uiprobe_run() {
    let reg = load_register();
    let findings = run_all(&reg);

    let found = gap_keys(&findings);
    let known: BTreeSet<String> = reg.known_gaps.iter().cloned().collect();
    let new: Vec<String> = found.difference(&known).cloned().collect();
    let stale: Vec<String> = known.difference(&found).cloned().collect();

    print_summary(&findings, &new, &stale);

    let mode = std::env::var("OCTANS_UIPROBE_MODE").unwrap_or_else(|_| "check".into());
    write_report(&findings, &reg, &mode, &new, &stale);

    if mode == "report" {
        return; // discovery mode: surface everything, never fail.
    }

    // check mode: the harness must not have broken, and the gap set must match the baseline exactly.
    let panics: Vec<_> = findings
        .iter()
        .filter_map(|f| match f {
            Finding::Panic { location, message } => Some(format!("{location}: {message}")),
            _ => None,
        })
        .collect();
    assert!(panics.is_empty(), "uiprobe harness panicked: {panics:?}");
    assert!(
        new.is_empty() && stale.is_empty(),
        "UI-capability gaps drifted from the baseline.\n  new (regressions / newly-found): {new:?}\n  \
         now-fixed (remove from known_gaps): {stale:?}\n  \
         Re-run in report mode to see all findings, then update uiprobe_register.json."
    );
}
