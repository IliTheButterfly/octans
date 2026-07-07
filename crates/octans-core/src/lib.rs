//! `octans-core` — the engine spine.
//!
//! Octans is a realtime, push-based, visually-authored node engine that compiles to an
//! embeddable, self-optimizing component. This crate is the v0 vertical slice: it holds
//! everything for now, and per the build-order discipline we split out `octans-runtime`,
//! `octans-nodes`, `octans-codegen`, etc. only when real code forces a seam — never as
//! empty scaffolding (the mistake that sank the previous Rust attempt).
//!
//! Load-bearing decisions exercised by the slice:
//! - **Open, named type system** — stable string [`TypeId`]s, not `std::any::TypeId`.
//! - **Type-erased value handles** — [`Value`] is `Arc`-backed; cloning shares, never copies.
//! - **Connect-time type checking** — [`Graph::connect`] rejects mismatches, pointing at ports.
//! - **Compile-once / run-many** — [`Mira`] (the interpreter engine) builds a topological
//!   order, then runs ticks and times them.

pub(crate) mod body;
pub mod catalog;
pub mod context;
pub mod control;
pub mod gather;
pub mod graph;
pub mod group;
pub mod group_io;
pub mod group_node;
pub mod interp;
pub mod map;
pub mod node;
pub mod params;
pub mod portal;
pub mod prims;
pub mod profile;
pub mod registry;
pub mod serial;
pub mod strategy;
pub mod value;
pub mod viz;

pub use catalog::{Catalog, NodeClass};
pub use context::{Context, Diagnostic, LogLevel};
pub use control::{
    BoolSwitch, BoolSwitchBuilder, BranchSwitch, BranchSwitchBuilder, Loop, LoopIndex, SimZone,
    Switch, LOOP_INDEX_PORT, LOOP_INDEX_TYPE,
};
pub use gather::{Gather, Scatter};
pub use graph::{tombstone, ConnectError, EdgeView, Graph, NodeId, TOMBSTONE_TYPE};
pub use group::{group, GroupBuilder, GroupInstance, GroupTemplate};
pub use group_io::{GroupIo, GROUP_INPUT_TYPE, GROUP_OUTPUT_TYPE};
pub use group_node::GroupNode;
pub use interp::{CompileError, Fault, Mira, Tick, TuneConfig, TuneResult, Tuner};
pub use map::Map;
pub use node::{Inputs, Node, Outputs, PortSpec};
pub use params::{ParamField, ParamKind, ParamSchema};
pub use portal::{Portal, PortalRead, PortalWrite};
pub use prims::register_primitives;
pub use profile::{NodeStat, Profile};
pub use registry::{
    de_via, eq_via, ser_via, Comparator, Deserializer, Registry, Serializer, TypeDescriptor,
};
pub use serial::{
    BodySpec, BoundarySpec, BuildError, DefaultSpec, EdgeSpec, GraphSpec, NodeRegistry, NodeSpec,
    PortalSpec,
};
pub use strategy::{Strategy, StrategyBuilder, StrategyHandle};
pub use value::{RegisteredType, Shape, TypeId, TypeSpec, Value};
