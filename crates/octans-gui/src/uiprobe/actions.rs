//! The **capability layer**: UI-level authoring actions over the headless [`Harness`], each of
//! which returns a [`Gap`] when the editor UI has no path for it.
//!
//! Fidelity note: the harness renders only the canvas (see `testkit.rs`), so wiring is driven as
//! a *real pin-drag gesture*, while add-node goes through the same backend the palette/add-menu
//! buttons call (`add_node_from_catalog`) — each **gated by the same predicate the UI uses to
//! decide whether to offer the action**. A failed predicate means the affordance would not be
//! shown, i.e. a genuine gap, not a harness limitation.

use crate::testkit::Harness;
use eframe::egui::PointerButton;
use octans_core::NodeId;

/// A place where the engine API can do something the editor UI cannot.
#[derive(Clone, Debug)]
pub(crate) struct Gap {
    /// The capability class: `add_node`, `wire`, `set_default`, `structural`.
    pub capability: String,
    /// What was attempted (a type id, port type, edge, or structural kind).
    pub target: String,
    /// Why the UI can't do it.
    pub reason: String,
}

impl Gap {
    /// Order- and index-independent identity used to match against the baseline.
    pub fn key(&self) -> String {
        format!("{}/{}", self.capability, self.target)
    }
}

/// The only port types with a socket-default editor. Mirrors `inspector::socket_val`
/// (inspector.rs, the `match ty_id` arm) — keep in sync if that list changes.
pub(crate) const SOCKET_EDITABLE: &[&str] = &[
    "octans.f64",
    "octans.f32",
    "octans.u8",
    "octans.u16",
    "octans.u32",
    "octans.u64",
    "octans.i32",
    "octans.i64",
    "octans.bool",
];

/// Structural constructs with a UI creation path (palette structural buttons + `add_blank_zone`
/// / capture-selection, see palette.rs & templates.rs). Notably absent: a bare `octans.core.switch`.
pub(crate) const STRUCTURAL_UI: &[&str] = &[
    "group",
    "map",
    "loop",
    "strategy",
    "branch_switch",
    "bool_switch",
    "sim",
];

/// Composite node type ids created via zone buttons rather than the catalog — so their absence
/// from the catalog is NOT an add-node gap. (Deferred from v1 scene recreation.)
pub(crate) const COMPOSITE_TYPES: &[&str] = &[
    "octans.core.map",
    "octans.core.loop",
    "octans.core.strategy",
    "octans.core.branch_switch",
    "octans.core.group",
    "octans.core.sim",
];

/// Does the app's catalog (== what the palette/add-menu browse) offer this type id?
pub(crate) fn catalog_has(h: &Harness, type_id: &str) -> bool {
    h.app.catalog.get(type_id).is_some()
}

/// UI authoring actions bound to a live harness.
pub(crate) struct UiActions<'h> {
    pub h: &'h mut Harness,
}

impl UiActions<'_> {
    /// Add a node the way the palette/add-menu would. Gap if the type isn't catalogued.
    pub fn try_add(&mut self, type_id: &str) -> Result<NodeId, Gap> {
        if !catalog_has(self.h, type_id) {
            return Err(Gap {
                capability: "add_node".into(),
                target: type_id.into(),
                reason: "not in the palette/add-menu catalog".into(),
            });
        }
        self.h
            .app
            .add_node_from_catalog(type_id)
            .ok_or_else(|| Gap {
                capability: "add_node".into(),
                target: type_id.into(),
                reason: "catalog add returned None".into(),
            })
    }

    /// Wire two ports by driving a real output-pin → input-pin drag, then verifying the exact edge
    /// appeared. Requires the nodes to have been positioned (see `probe::place_grid`).
    pub fn try_wire(
        &mut self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> Result<(), Gap> {
        let target = format!("{}.{} -> {}.{}", from.0, from_port, to.0, to_port);
        let (Some(orow), Some(irow)) = (
            self.port_row(from, from_port, true),
            self.port_row(to, to_port, false),
        ) else {
            return Err(Gap {
                capability: "wire".into(),
                target,
                reason: "port not found on node".into(),
            });
        };
        let a = self.h.out_pin(from.0, orow);
        let b = self.h.in_pin(to.0, irow);
        self.h.drag(PointerButton::Primary, a, b);
        if self.h.app.graph.has_edge(from, from_port, to, to_port) {
            return Ok(());
        }
        // Distinguish "the drag produced nothing" (a real wiring gap) from "it landed on some
        // other pin" (a harness layout ambiguity, not a UI bug).
        let landed_elsewhere = self
            .h
            .app
            .graph
            .edges()
            .any(|e| e.to == to && e.to_port == to_port);
        let reason = if landed_elsewhere {
            "drag connected a different source (harness layout ambiguity)"
        } else {
            "pin-drag produced no edge"
        };
        Err(Gap {
            capability: "wire".into(),
            target,
            reason: reason.into(),
        })
    }

    /// The port's row index (position in the node's inputs/outputs) — the coordinate the pin
    /// helpers address by.
    fn port_row(&self, id: NodeId, port: &str, output: bool) -> Option<usize> {
        let n = self.h.app.graph.node(id)?;
        let ports = if output { n.outputs() } else { n.inputs() };
        ports.iter().position(|p| p.name == port)
    }
}
