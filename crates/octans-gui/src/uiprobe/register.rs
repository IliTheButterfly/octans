//! The **register** — the editable list of things to try, kept as data (JSON) so probes can be
//! added/removed without touching the harness code or the skill. Loaded at test time from
//! `<crate>/uiprobe_register.json`.

use serde::Deserialize;

/// The whole register file.
#[derive(Deserialize, Default)]
pub(crate) struct Register {
    /// Built-in scenes to recreate through the UI (by `SceneKind` name: `blank`, `diagnostics`, …).
    #[serde(default)]
    pub scenes: Vec<String>,
    /// Atomic capability probes ("can the UI do X?").
    #[serde(default)]
    pub probes: Vec<Probe>,
    /// The living baseline of gaps we already know about. A run is clean iff the gaps it finds
    /// exactly equal this set (see the check-mode contract in `mod.rs`).
    #[serde(default)]
    pub known_gaps: Vec<String>,
}

/// One atomic capability probe. `kind` tags the variant.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Probe {
    /// Can this node type be added from the palette / add-menu? (gap if not catalogued)
    AddNode { target: String },
    /// Can an unconnected input of this port type get a socket-default editor? (gap if unsupported)
    SetDefault { ty: String },
    /// Is there a UI path to create this structural construct? (gap if no button/zone for it)
    Structural { target: String },
    /// Add this node type, then File→Save and File→Load — does it survive? (gap if it has no
    /// serde factory and gets dropped, even though the palette lets you add it)
    RoundTrip { target: String },
}
