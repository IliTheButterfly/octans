//! Portals — temporal feedback edges (z⁻¹).
//!
//! A portal lets a value computed *downstream* feed back to an input *upstream* without
//! creating a dataflow cycle: a [`PortalWrite`] stores a value during a tick, and a
//! [`PortalRead`] yields the value written on the *previous* tick. Double-buffered and swapped
//! at each tick boundary, so a read never observes the current tick's write — the scheduler
//! still sees a DAG.
//!
//! Portals are for **cross-node temporal feedback** (a downstream result driving an upstream
//! input next tick). Node-*local* state (accumulators, controller memory) belongs in a node's
//! `Local` instead.

use crate::context::Context;
use crate::node::{Inputs, Node, Outputs, PortSpec};
use crate::value::{TypeSpec, Value};
use std::any::Any;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// A depth-`n` delay line: `ring.front()` is what a read sees this tick (written `n` ticks ago),
/// `pending` is this tick's write. At the tick boundary the write enters the ring and the oldest
/// value leaves — so `depth = 1` is the classic z⁻¹ (last tick), `depth = n` is z⁻ⁿ.
struct Slots {
    ring: VecDeque<Value>,
    pending: Value,
}

/// A cloneable handle to one temporal feedback slot. Clone to make matching reader/writer ends.
#[derive(Clone)]
pub struct Portal {
    ty: TypeSpec,
    slots: Arc<Mutex<Slots>>,
}

impl Portal {
    /// A z⁻¹ portal (reads last tick's write).
    pub fn new(ty: TypeSpec, initial: Value) -> Self {
        Self::with_depth(ty, initial, 1)
    }

    /// A z⁻ⁿ portal: a read yields the value written `depth` ticks ago (`depth` clamped to ≥ 1).
    pub fn with_depth(ty: TypeSpec, initial: Value, depth: usize) -> Self {
        let depth = depth.max(1);
        let ring = VecDeque::from(vec![initial.clone(); depth]);
        Self {
            ty,
            slots: Arc::new(Mutex::new(Slots {
                ring,
                pending: initial,
            })),
        }
    }

    /// This portal's delay depth (`n` in z⁻ⁿ).
    pub fn depth(&self) -> usize {
        self.slots.lock().unwrap().ring.len()
    }

    /// A source node yielding the previous tick's value on `out_port`.
    pub fn reader(&self, out_port: &'static str) -> PortalRead {
        PortalRead {
            portal: self.clone(),
            out_port,
        }
    }

    /// A sink node capturing `in_port` into the portal for the next tick.
    pub fn writer(&self, in_port: &'static str) -> PortalWrite {
        PortalWrite {
            portal: self.clone(),
            in_port,
        }
    }

    /// Whether two handles refer to the same feedback slot (identity, not value equality).
    pub(crate) fn same_slots(&self, other: &Portal) -> bool {
        Arc::ptr_eq(&self.slots, &other.slots)
    }

    /// Promote this tick's write to be next tick's read. Called by the interpreter at the tick
    /// boundary.
    pub(crate) fn swap(&self) {
        let mut guard = self.slots.lock().unwrap();
        let p = guard.pending.clone();
        guard.ring.push_back(p);
        guard.ring.pop_front(); // drop the value the reader just consumed (keeps length == depth)
    }
}

/// The read end of a [`Portal`] — a source that emits last tick's value.
pub struct PortalRead {
    portal: Portal,
    out_port: &'static str,
}

impl Node for PortalRead {
    fn node_type(&self) -> &'static str {
        "octans.core.portal_read"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn outputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new(self.out_port, self.portal.ty.clone())]
    }
    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        _inputs: &Inputs,
        outputs: &mut Outputs,
    ) {
        let v = self
            .portal
            .slots
            .lock()
            .unwrap()
            .ring
            .front()
            .expect("portal ring is non-empty (depth >= 1)")
            .clone();
        outputs.set_value(self.out_port, v);
    }
}

/// The write end of a [`Portal`] — a sink that captures a value for next tick.
pub struct PortalWrite {
    portal: Portal,
    in_port: &'static str,
}

impl Node for PortalWrite {
    fn node_type(&self) -> &'static str {
        "octans.core.portal_write"
    }
    fn inputs(&self) -> Vec<PortSpec> {
        vec![PortSpec::new(self.in_port, self.portal.ty.clone())]
    }
    fn outputs(&self) -> Vec<PortSpec> {
        Vec::new()
    }
    fn process(
        &self,
        _ctx: &Context,
        _local: &mut dyn Any,
        inputs: &Inputs,
        _outputs: &mut Outputs,
    ) {
        let v = inputs.value(self.in_port).clone();
        self.portal.slots.lock().unwrap().pending = v;
    }
}
