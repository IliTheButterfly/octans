//! Octans GUI — a read-only "watch it run" visualizer for an Octans graph.
//!
//! All logic lives in the library (and sibling modules) so it compiles and unit-tests headlessly.
//! The only window-opening call (`eframe::run_native`) lives in `src/main.rs`, which `cargo
//! test`/`clippy` compile but never execute — so CI never needs a display.

pub mod canvas;
pub mod chrome;
pub mod composite_props;
pub mod containers;
pub mod editops;
pub mod history;
pub mod inspector;
pub mod keymap;
pub mod layout;
pub mod log_panel;
pub mod model;
pub mod navigate;
pub mod palette;
pub mod params;
pub mod preview;
pub mod profiler;
pub mod pyxis;
pub mod scene;
pub mod schedule;
pub mod screenshot;
pub mod templates;
#[cfg(test)]
pub(crate) mod testkit;
pub mod theme;
#[cfg(test)]
mod uiprobe;
pub mod viewport;
pub mod zone;

use eframe::egui;
use octans_core::{
    BodySpec, Catalog, Diagnostic, Fault, Graph, GraphSpec, Mira, NodeId, NodeRegistry, Registry,
    StrategyHandle, Tick, TuneResult, Value,
};
use scene::SceneKind;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

pub(crate) use octans_nodes::register_std_factories as register_std_factories_all;

/// Format a duration compactly (ms above 1ms, else µs). Shared by the profiler/schedule panels.
pub(crate) fn fmt_dur(d: Duration) -> String {
    let us = d.as_secs_f64() * 1e6;
    if us >= 1000.0 {
        format!("{:.2} ms", us / 1000.0)
    } else {
        format!("{us:.1} µs")
    }
}

/// What backs a placed composite node (map/loop/strategy/branch switch): its kind, the
/// template(s) behind each branch, and the loop count — enough to rebuild it (redo, zone sync)
/// and to render its branches as tabs.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct CompositeInfo {
    pub kind: String,
    pub branches: Vec<String>,
    pub count: usize,
    /// Optional per-branch display names (Blender lets you name a Switch case). Shorter than or
    /// equal to `branches`; a missing entry falls back to the branch's template name. Defaulted
    /// so older saved graphs (no labels) still load.
    #[serde(default)]
    pub labels: Vec<String>,
}

impl CompositeInfo {
    /// Display name for branch `i`: the user's label if set, else the backing template name.
    pub fn label_for(&self, i: usize) -> &str {
        self.labels
            .get(i)
            .filter(|s| !s.is_empty())
            .or_else(|| self.branches.get(i))
            .map(|s| s.as_str())
            .unwrap_or("")
    }
}

/// A composite node captured for the clipboard: which flat-`BodySpec` slot it occupies, its
/// `CompositeInfo`, and the private (zone) body specs it references — carried along so paste can
/// re-register them fresh and rebuild the closure-backed node the flat spec can't express.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ClipComposite {
    pub local: usize,
    pub info: CompositeInfo,
    pub bodies: Vec<(String, BodySpec)>,
}

/// Which tab the right side panel (the Blender-style properties region) shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RightTab {
    Properties,
    Profiler,
}

/// Run-control mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Stopped,
    Stepping,
    Playing,
}

/// How many ticks to run this frame. Pure (no egui) → unit-tested. `Stepping` yields exactly one
/// (the caller then flips back to `Stopped`); `Playing` accumulates wall-time at `tick_hz`.
pub fn ticks_to_run(run: RunState, tick_hz: f32, dt: f32, acc: &mut f32) -> u32 {
    match run {
        RunState::Stopped => 0,
        RunState::Stepping => 1,
        RunState::Playing => {
            if tick_hz <= 0.0 {
                return 0;
            }
            let period = 1.0 / tick_hz;
            *acc += dt;
            let mut n = 0;
            while *acc >= period {
                *acc -= period;
                n += 1;
                if n >= 16 {
                    *acc = 0.0; // don't spiral if the frame stalled
                    break;
                }
            }
            n
        }
    }
}

/// What the panels need from the most recent tick (`Tick` isn't `Clone` and borrows the engine).
#[derive(Default, Clone)]
pub struct TickSnapshot {
    pub latency: Duration,
    pub faulted: HashSet<NodeId>,
    pub skipped: HashSet<NodeId>,
    pub fault_msgs: Vec<Fault>,
}

/// A capped ring of diagnostics accumulated across ticks.
pub struct LogRing {
    buf: VecDeque<Diagnostic>,
    cap: usize,
}

impl LogRing {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap,
        }
    }
    pub fn extend(&mut self, ds: impl IntoIterator<Item = Diagnostic>) {
        for d in ds {
            if self.buf.len() == self.cap {
                self.buf.pop_front();
            }
            self.buf.push_back(d);
        }
    }
    pub fn clear(&mut self) {
        self.buf.clear();
    }
    pub fn iter(&self) -> impl Iterator<Item = &Diagnostic> {
        self.buf.iter()
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }
}

/// Pan/zoom transform for the canvas.
#[derive(Clone, Copy)]
pub struct Camera {
    pub pan: egui::Vec2,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan: egui::vec2(40.0, 40.0),
            zoom: 1.0,
        }
    }
}

impl Camera {
    /// World → screen, given the canvas's screen-space origin (its top-left).
    pub fn to_screen(&self, world: egui::Pos2, origin: egui::Pos2) -> egui::Pos2 {
        origin + (world.to_vec2() * self.zoom + self.pan)
    }
    pub fn to_screen_rect(&self, world: egui::Rect, origin: egui::Pos2) -> egui::Rect {
        egui::Rect::from_min_max(
            self.to_screen(world.min, origin),
            self.to_screen(world.max, origin),
        )
    }
}

/// Profiler table sort key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ProfileKey {
    Id,
    Type,
    Last,
    Mean,
    Max,
    Samples,
}

#[derive(Clone, Copy)]
pub struct ProfileSort {
    pub key: ProfileKey,
    pub desc: bool,
}

impl Default for ProfileSort {
    fn default() -> Self {
        Self {
            key: ProfileKey::Mean,
            desc: true,
        }
    }
}

/// The application: owns the live graph + engine and the read-only view/run state.
pub struct OctansApp {
    pub(crate) graph: Graph,
    /// `None` when the current (edited) graph doesn't compile — see `compile_error`.
    pub(crate) engine: Option<Mira>,
    pub(crate) compile_error: Option<String>,
    pub(crate) view: model::ViewGraph,
    pub(crate) layout: layout::Layout,

    pub(crate) scene_kind: SceneKind,
    pub(crate) run: RunState,
    pub(crate) tick_hz: f32,
    pub(crate) accumulator: f32,
    pub(crate) tick_count: u64,
    pub(crate) last_tick: Option<TickSnapshot>,

    pub(crate) log: LogRing,
    pub(crate) camera: Camera,
    pub(crate) follow_log: bool,
    pub(crate) show_latency_overlay: bool,
    pub(crate) show_critical_path: bool,
    pub(crate) profiler_sort: ProfileSort,

    // data viewers (feature 3)
    pub(crate) selected: Option<NodeId>,
    /// Latest tick's outputs, keyed by (node, port). `Value` is `Arc`-backed → cheap to clone.
    pub(crate) values: HashMap<(usize, &'static str), Value>,
    /// Recent numeric components per output port, for sparklines.
    pub(crate) history: HashMap<(usize, &'static str), VecDeque<Vec<f64>>>,
    /// Cached image textures, with the tick they were uploaded on.
    pub(crate) textures: HashMap<(usize, &'static str), (u64, egui::TextureHandle)>,

    // autotuner / strategies (feature 4)
    pub(crate) strategies: Vec<(NodeId, StrategyHandle)>,
    pub(crate) tune_results: HashMap<usize, TuneResult>,
    /// An in-flight incremental tune, stepped across frames (progress bar). None when idle.
    pub(crate) tune_run: Option<octans_core::Tuner>,
    pub(crate) tune_warmup: usize,
    pub(crate) tune_trials: usize,

    // node catalog / palette (editor groundwork)
    pub(crate) catalog: Catalog,
    pub(crate) show_palette: bool,
    /// Element type + arity chosen in the palette's structural pickers.
    pub(crate) palette_elem: String,
    pub(crate) palette_arity: usize,
    /// Palette search filter.
    pub(crate) palette_filter: String,
    /// Transient message from the last rejected edit (e.g. a type-mismatched wire).
    pub(crate) edit_error: Option<String>,
    /// Manual node positions (world top-left), overriding auto-layout where set. Keyed by NodeId.0.
    pub(crate) manual_pos: HashMap<usize, egui::Pos2>,
    /// Serde factories, for rebuilding a node from edited config (param editing / load /
    /// data-defined group templates, which hold a shared reference).
    pub(crate) node_registry: Arc<NodeRegistry>,
    /// The config being edited in the inspector: `(node, json)`. Reloaded when selection changes.
    pub(crate) param_edit: Option<(usize, serde_json::Value)>,

    // save / load
    pub(crate) graph_path: String,
    pub(crate) io_status: Option<String>,

    /// Last known canvas size (for fit-view).
    pub(crate) canvas_size: egui::Vec2,
    pub(crate) show_help: bool,
    pub(crate) show_viewport: bool,
    pub(crate) vp_yaw: f32,
    pub(crate) vp_pitch: f32,
    pub(crate) vp_scale: f32,

    // structural editing: selection set + data-defined group templates
    pub(crate) sel_set: HashSet<usize>,
    pub(crate) templates: Vec<(String, BodySpec)>,
    /// Bodies that belong PRIVATELY to a container (a loop/switch case) — auto-created, edited
    /// in-place by entering the zone, and never surfaced as reusable Group templates. Only real
    /// Groups appear in the templates UI; these are an implementation detail of the zone.
    pub(crate) private_bodies: HashSet<String>,
    /// Visible group frames: template name + the member node ids of one instantiation.
    pub(crate) group_frames: Vec<(String, Vec<usize>)>,
    /// Which templates back a composite node (map/loop/strategy/branch_switch), for the tab view.
    pub(crate) composite_branches: HashMap<usize, CompositeInfo>,
    /// Selected tab in the branch views.
    pub(crate) branch_tab: usize,
    /// A pending "enter this composite" request (Tab / ⛶ / double-click), consumed next frame.
    pub(crate) enter_request: Option<usize>,
    /// The recursion stack of parent documents while editing group/loop bodies (Blender's Tab).
    pub(crate) edit_stack: Vec<crate::navigate::EditLevel>,
    /// Inside a body: the interface (in/out markers) is selected → the properties panel edits the
    /// loop/branch's boundary contract (Blender's Group Input/Output).
    pub(crate) iface_selected: bool,
    /// The Shift+A / right-click add-menu: `(screen pos, world pos)` where it opened.
    pub(crate) add_menu_at: Option<(egui::Pos2, egui::Pos2)>,
    pub(crate) add_menu_filter: String,
    /// Right-click on a wire opens a small context menu: `(screen pos, world pos, from, from_port,
    /// to, to_port)`. Blender's link menu (Insert Reroute / Delete Link).
    pub(crate) wire_menu: Option<(egui::Pos2, egui::Pos2, usize, String, usize, String)>,
    /// Draft name/type for the "add port" row of the Group I/O editor.
    pub(crate) new_port_name: String,
    /// In-progress case-tab rename `((composite id, case index), buffer)` — committed on Enter /
    /// focus loss so a global template rename fires once, not per keystroke.
    pub(crate) case_name_edit: Option<((usize, usize), String)>,
    pub(crate) new_port_type: String,
    pub(crate) template_counter: usize,
    pub(crate) loop_count: usize,

    /// Author-registered property renderers (Unity-style field drawers + node editors).
    pub(crate) property_renderers: crate::params::PropertyRenderers,
    /// Which tab the right side panel shows.
    pub(crate) right_tab: RightTab,
    /// The right side panel's visibility (N toggles it, Blender-style).
    pub(crate) show_right_panel: bool,
    /// Rebindable keymap — the future keybind editor mutates this table.
    pub(crate) keymap: Vec<keymap::Keybind>,
    /// Composites drawn collapsed (default is the expanded container box).
    pub(crate) collapsed: HashSet<usize>,
    /// Selected branch tab per composite node.
    pub(crate) branch_tab_of: HashMap<usize, usize>,
    /// A node selected INSIDE a composite container: (composite id, branch idx, body node idx).
    pub(crate) body_sel: Option<(usize, usize, usize)>,
    /// The template-node config being edited (keyed by `body_sel`).
    pub(crate) body_param_edit: Option<((usize, usize, usize), serde_json::Value)>,
    /// Laid-out body views per template name (invalidated on any edit).
    pub(crate) body_cache: HashMap<String, crate::containers::BodyCache>,
    /// Per-composite container draw info, refreshed by `relayout`.
    pub(crate) containers: HashMap<usize, crate::containers::ContainerDraw>,

    // undo / redo
    pub(crate) undo_stack: Vec<history::EditAction>,
    pub(crate) redo_stack: Vec<history::EditAction>,
    /// A node drag in progress: `(grabbed node, [(member, its before-position)])`. When the
    /// grabbed node is part of a multi-selection, every selected node moves together.
    pub(crate) drag_start: Option<DragGroup>,
    /// A group-frame header drag in progress (moves all the frame's members together).
    pub(crate) frame_drag: Option<FrameDrag>,
    /// A wire dropped in empty space, awaiting the add-menu's node choice (link-drag-search).
    pub(crate) pending_wire: Option<PendingWire>,
    /// A wire grabbed off a connected input (Blender: drag a linked input to move its link). Holds
    /// the source `(output node, port)`; the edge is removed on grab and re-made on drop (or left
    /// deleted if dropped in empty space).
    pub(crate) wire_grab: Option<(NodeId, String)>,
    /// Box-select anchor (screen space) while a Shift-drag rectangle is active.
    pub(crate) box_sel: Option<egui::Pos2>,
    /// Copied subgraph (nodes + internal edges), for paste. Captured via `selection_spec`.
    pub(crate) clipboard: Option<BodySpec>,
    /// World offsets of each clipboard node from the selection's top-left, in the SAME order as
    /// `clipboard`'s nodes (sorted node ids). Lets paste reproduce the copied arrangement instead
    /// of re-gridding it. Empty ⇒ fall back to a grid.
    pub(crate) clipboard_layout: Vec<egui::Vec2>,
    /// Composite nodes in the clipboard selection, keyed by their index into `clipboard.nodes`.
    /// A composite's `to_json` is null (it carries a closure, not serde config), so paste can't
    /// rebuild it from the flat `BodySpec` — it rebuilds from the captured `CompositeInfo` + the
    /// private body specs the composite references (re-registered fresh, like duplicate).
    pub(crate) clipboard_composites: Vec<ClipComposite>,
    /// Last add-menu / right-click world position — where paste drops the copied nodes.
    pub(crate) last_cursor_world: egui::Pos2,
    /// Counter for auto-naming annotation frames (Ctrl+J).
    pub(crate) frame_counter: usize,
    /// Plain nodes collapsed to a header-only bar (Blender's H), by id.
    pub(crate) node_collapsed: HashSet<usize>,
    /// Nodes whose last-tick output is previewed inline on the canvas (Blender's node preview), by id.
    pub(crate) previewed: HashSet<usize>,
    /// The in-progress Ctrl+RMB knife stroke (screen points); severs every wire it crosses.
    pub(crate) cut_stroke: Vec<egui::Pos2>,
    /// Whether the Blender theme has been installed (once, on first frame).
    pub(crate) themed: bool,
    /// Dev/CI screenshot capture state (from `OCTANS_SCREENSHOT`); `None` in normal use.
    pub(crate) screenshot: Option<screenshot::Screenshot>,
    /// Per-node header color override (Blender's node color tags), by id → sRGB.
    pub(crate) node_colors: HashMap<usize, [u8; 3]>,
    /// Custom display labels per node (rename), by id.
    pub(crate) node_labels: HashMap<usize, String>,
    /// The find/select query (Ctrl+F); highlights matching nodes.
    pub(crate) find_query: String,
    pub(crate) show_find: bool,
    /// When `Some`, every recorded edit is buffered here instead of the undo stack, so a
    /// multi-step operation (multi-delete, make-links) collapses to ONE `Compound` undo. Managed
    /// by `batched` — never set directly.
    pub(crate) edit_batch: Option<Vec<history::EditAction>>,
    /// Box-select armed by the B key: the next canvas drag rubber-band-selects (replace) instead
    /// of panning, even without Shift held. Cleared once consumed or on Esc.
    pub(crate) box_arm: bool,
    /// Knife armed by the K key: the next left-drag lays a cut stroke (severing crossed wires)
    /// instead of panning — an alternative to the Ctrl+RMB gesture. Cleared on cut or Esc.
    pub(crate) knife_arm: bool,
    /// The in-flight box-select clears the selection first (B-armed replace) vs. extends it (Shift).
    pub(crate) box_replace: bool,
    /// Keyboard grab/move in progress (Blender's G): selection follows the cursor until a click
    /// commits or Esc/RMB cancels; X/Y locks the axis.
    pub(crate) move_mode: Option<MoveMode>,
    /// Inline node rename in progress (F2): `(node id, draft text)`.
    pub(crate) rename_active: Option<(usize, String)>,
    /// The source of an in-progress wire drag: `(node, port, is_output)`. Drives live
    /// compatible-socket highlighting (Blender greys the sockets you can't drop on). Set when a
    /// pin drag starts, cleared when it stops.
    pub(crate) drag_src: Option<(NodeId, String, bool)>,
    /// Node Wrangler "lazy connect": the source node of an Alt+RMB drag. On release over another
    /// node their first type-compatible ports auto-wire (no need to aim at the sockets).
    pub(crate) lazy_connect: Option<usize>,
}

/// A moving node during a grab: `(id, its manual_pos before the grab, its start top-left)`.
pub(crate) type GrabMember = (usize, Option<(f32, f32)>, egui::Pos2);

/// A keyboard grab (G): the moving nodes and their start state so an Esc can restore them.
pub(crate) struct MoveMode {
    /// Cursor world position when the grab began.
    pub origin: egui::Pos2,
    /// Each moving node + its manual_pos before the grab (for cancel) + its start top-left.
    pub members: Vec<GrabMember>,
    /// Axis lock: `Some(true)` = X only, `Some(false)` = Y only, `None` = free.
    pub axis: Option<bool>,
}

/// A drag in progress: the grabbed node id + every moving member with its pre-drag position.
pub(crate) type DragGroup = (usize, Vec<(usize, Option<(f32, f32)>)>);
/// A group-frame drag in progress: `(frame name, [(member, its before-position)])`.
pub(crate) type FrameDrag = (String, Vec<(usize, Option<(f32, f32)>)>);

/// A wire drag released in empty canvas — the pending endpoint the add-menu will auto-connect to
/// (link-drag-search). Carries the port's type so the menu can filter to compatible nodes.
#[derive(Clone)]
pub(crate) enum PendingWire {
    /// Dragged from a node OUTPUT; the created node's first compatible INPUT gets wired.
    FromOutput(NodeId, String, octans_core::TypeSpec),
    /// Dragged from a node INPUT; the created node's first compatible OUTPUT feeds it.
    ToInput(NodeId, String, octans_core::TypeSpec),
}

impl OctansApp {
    pub fn new(_cc: &eframe::CreationContext<'_>, kind: SceneKind) -> Self {
        Self::from_scene(kind)
    }

    /// Construct without an eframe context (everything here is plain data) — used by `new` and by
    /// headless tests.
    pub fn from_scene(kind: SceneKind) -> Self {
        let mut app = Self::from_scene_inner(kind);
        // Zone interfaces become first-class Group I/O nodes (edited like any node).
        app.migrate_templates_to_group_io();
        // Composites claim their container size (demo scenes arrive with boxes visible).
        app.relayout();
        // Pin the startup layout so later edits (cut a wire, delete a node) never re-flow the
        // graph — only the demo scenes are auto-laid; everything after keeps its placement.
        app.pin_positions();
        app
    }

    fn from_scene_inner(kind: SceneKind) -> Self {
        let scene = kind.build();
        let view = model::ViewGraph::from_graph(&scene.graph);
        let layout = layout::layout(&view);
        let mut catalog = Catalog::new();
        octans_nodes::register_std_catalog(&mut catalog);
        let mut node_registry = NodeRegistry::new();
        octans_nodes::register_std_factories(&mut node_registry);
        let node_registry = Arc::new(node_registry);
        Self {
            graph: scene.graph,
            engine: Some(scene.engine),
            compile_error: None,
            view,
            layout,
            scene_kind: kind,
            run: RunState::Stopped,
            tick_hz: 10.0,
            accumulator: 0.0,
            tick_count: 0,
            last_tick: None,
            log: LogRing::new(2000),
            camera: Camera::default(),
            follow_log: true,
            show_latency_overlay: false,
            show_critical_path: false,
            profiler_sort: ProfileSort::default(),
            selected: None,
            values: HashMap::new(),
            history: HashMap::new(),
            textures: HashMap::new(),
            strategies: scene.strategies,
            group_frames: scene.frames,
            composite_branches: scene.composites,
            template_counter: scene.templates.len(),
            templates: scene.templates,
            private_bodies: HashSet::new(),
            tune_results: HashMap::new(),
            tune_run: None,
            tune_warmup: 2,
            tune_trials: 5,
            catalog,
            show_palette: false,
            palette_elem: "octans.f64".to_string(),
            palette_arity: 3,
            palette_filter: String::new(),
            edit_error: None,
            manual_pos: HashMap::new(),
            node_registry,
            param_edit: None,
            graph_path: "octans_graph.json".to_string(),
            io_status: None,
            canvas_size: egui::vec2(800.0, 600.0),
            show_help: false,
            show_viewport: false,
            vp_yaw: 0.6,
            vp_pitch: 0.4,
            vp_scale: 40.0,
            sel_set: HashSet::new(),
            branch_tab: 0,
            enter_request: None,
            edit_stack: Vec::new(),
            iface_selected: false,
            add_menu_at: None,
            add_menu_filter: String::new(),
            wire_menu: None,
            new_port_name: String::new(),
            case_name_edit: None,
            new_port_type: "octans.f64".to_string(),
            loop_count: 3,
            property_renderers: crate::params::PropertyRenderers::default(),
            right_tab: RightTab::Properties,
            show_right_panel: true,
            keymap: keymap::default_keymap(),
            collapsed: HashSet::new(),
            branch_tab_of: HashMap::new(),
            body_sel: None,
            body_param_edit: None,
            body_cache: HashMap::new(),
            containers: HashMap::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            drag_start: None,
            frame_drag: None,
            pending_wire: None,
            wire_grab: None,
            box_sel: None,
            clipboard: None,
            clipboard_layout: Vec::new(),
            clipboard_composites: Vec::new(),
            last_cursor_world: egui::pos2(60.0, 60.0),
            frame_counter: 0,
            node_collapsed: HashSet::new(),
            previewed: HashSet::new(),
            cut_stroke: Vec::new(),
            themed: false,
            screenshot: screenshot::Screenshot::from_env(),
            node_colors: HashMap::new(),
            node_labels: HashMap::new(),
            find_query: String::new(),
            show_find: false,
            edit_batch: None,
            box_arm: false,
            knife_arm: false,
            box_replace: false,
            move_mode: None,
            rename_active: None,
            drag_src: None,
            lazy_connect: None,
        }
    }

    /// `(id, display name)` of every registered engine type, sorted — feeds the type pickers.
    pub(crate) fn type_list(&self) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = self
            .graph
            .registry()
            .iter_types()
            .map(|d| (d.id.to_string(), d.name.to_string()))
            .collect();
        v.sort();
        v
    }

    /// Register a custom **field** renderer (Unity `PropertyDrawer`): fields declared
    /// `#[param(custom = "id")]` render through it.
    pub fn register_field_renderer(
        &mut self,
        id: impl Into<String>,
        f: impl Fn(&mut egui::Ui, &mut serde_json::Value, &crate::params::TypeList) -> bool
            + Send
            + Sync
            + 'static,
    ) {
        self.property_renderers.register_field(id, f);
    }

    /// Register a whole-node property editor (Unity `CustomEditor`) keyed by node type id.
    pub fn register_node_editor(
        &mut self,
        type_id: impl Into<String>,
        f: impl Fn(&mut egui::Ui, &mut serde_json::Value, &crate::params::TypeList) -> bool
            + Send
            + Sync
            + 'static,
    ) {
        self.property_renderers.register_node_editor(type_id, f);
    }

    /// Save the graph (as a `GraphSpec`) plus manual node positions to `graph_path`. Node types
    /// without a serde factory serialize with a null config and won't load back — the load side
    /// reports that precisely.
    pub(crate) fn save_graph(&mut self) {
        let layout: Vec<(usize, f32, f32)> = self
            .manual_pos
            .iter()
            .map(|(i, p)| (*i, p.x, p.y))
            .collect();
        // Composite nodes (map/loop/strategy/branch_switch) serialize a null config; bake in
        // what rebuilds them — their branch template names and loop count.
        let mut spec = self.graph.to_spec();
        for (id, info) in &self.composite_branches {
            if let Some(ns) = spec.nodes.get_mut(*id) {
                ns.config = serde_json::json!({
                    "branches": info.branches,
                    "count": info.count,
                });
            }
        }
        let doc = serde_json::json!({
            "graph": spec,
            "layout": layout,
            "templates": self.templates,
            "private_bodies": self.private_bodies,
            "frames": self.group_frames,
            "composites": self.composite_branches,
            "collapsed": self.collapsed,
            "branch_tabs": self.branch_tab_of,
            "muted": self.graph.muted_nodes().map(|n| n.0).collect::<Vec<_>>(),
            "node_collapsed": self.node_collapsed,
            "previewed": self.previewed,
            "node_colors": self.node_colors,
            "node_labels": self.node_labels,
        });
        let res = serde_json::to_string_pretty(&doc)
            .map_err(|e| e.to_string())
            .and_then(|s| std::fs::write(&self.graph_path, s).map_err(|e| e.to_string()));
        self.io_status = Some(match res {
            Ok(()) => format!("saved → {}", self.graph_path),
            Err(e) => format!("save failed: {e}"),
        });
    }

    /// Emit Rust builder source for the current graph (octans-codegen) beside `graph_path`.
    pub(crate) fn export_rust(&mut self) {
        let src = octans_codegen::emit_rust(&self.graph.to_spec());
        let path = format!("{}.rs", self.graph_path.trim_end_matches(".json"));
        self.io_status = Some(match std::fs::write(&path, src) {
            Ok(()) => format!("exported → {path}"),
            Err(e) => format!("export failed: {e}"),
        });
    }

    /// Load a graph + layout from `graph_path`, rebuilding via the serde factories.
    pub(crate) fn load_graph(&mut self) {
        let doc: serde_json::Value = match std::fs::read_to_string(&self.graph_path)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str(&t).map_err(|e| e.to_string()))
        {
            Ok(v) => v,
            Err(e) => {
                self.io_status = Some(format!("load failed: {e}"));
                return;
            }
        };
        let spec: GraphSpec =
            match serde_json::from_value(doc.get("graph").cloned().unwrap_or_default()) {
                Ok(s) => s,
                Err(e) => {
                    self.io_status = Some(format!("bad graph: {e}"));
                    return;
                }
            };
        let templates: Vec<(String, octans_core::BodySpec)> = doc
            .get("templates")
            .and_then(|t| serde_json::from_value(t.clone()).ok())
            .unwrap_or_default();
        let composites: HashMap<usize, CompositeInfo> = doc
            .get("composites")
            .and_then(|t| serde_json::from_value(t.clone()).ok())
            .unwrap_or_default();
        let mut reg = Registry::new();
        octans_core::register_primitives(&mut reg);
        octans_nodes::register_node_types(&mut reg);
        octans_nodes::register_tracking_types(&mut reg);
        // Composites can't be rebuilt by the plain factories — extend them with the file's
        // templates. Construction asserts (e.g. mismatched branch signatures) surface as a
        // load error, not a crash.
        let built = if composites.is_empty() {
            spec.build(reg, &self.node_registry)
        } else {
            let facs = Self::composite_factories(&templates, self.node_registry.clone());
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| spec.build(reg, &facs)))
            {
                Ok(r) => r,
                Err(_) => {
                    self.io_status = Some(
                        "load failed: a composite in the file couldn't be rebuilt \
                         (missing or incompatible template?)"
                            .into(),
                    );
                    return;
                }
            }
        };
        match built {
            Ok(graph) => {
                self.graph = graph;
                self.strategies.clear();
                self.tune_results.clear();
                self.tune_run = None;
                self.selected = None;
                self.manual_pos.clear();
                if let Some(arr) = doc.get("layout").and_then(|l| l.as_array()) {
                    for e in arr {
                        if let Some(a) = e.as_array() {
                            if let (Some(i), Some(x), Some(y)) = (
                                a.first().and_then(|v| v.as_u64()),
                                a.get(1).and_then(|v| v.as_f64()),
                                a.get(2).and_then(|v| v.as_f64()),
                            ) {
                                self.manual_pos
                                    .insert(i as usize, egui::pos2(x as f32, y as f32));
                            }
                        }
                    }
                }
                self.templates = templates;
                self.migrate_templates_to_group_io();
                self.template_counter = self.templates.len();
                self.private_bodies = doc
                    .get("private_bodies")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.group_frames = doc
                    .get("frames")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.composite_branches = composites;
                self.collapsed = doc
                    .get("collapsed")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.branch_tab_of = doc
                    .get("branch_tabs")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                if let Some(muted) = doc
                    .get("muted")
                    .and_then(|t| serde_json::from_value::<Vec<usize>>(t.clone()).ok())
                {
                    for i in muted {
                        self.graph.set_muted(NodeId(i), true);
                    }
                }
                self.node_collapsed = doc
                    .get("node_collapsed")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.previewed = doc
                    .get("previewed")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.node_colors = doc
                    .get("node_colors")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.node_labels = doc
                    .get("node_labels")
                    .and_then(|t| serde_json::from_value(t.clone()).ok())
                    .unwrap_or_default();
                self.body_sel = None;
                self.body_param_edit = None;
                // A factory-built Strategy hides its handle; rebuild those through the normal
                // helper so the Pyxis panel can drive them.
                let strats: Vec<(usize, CompositeInfo)> = self
                    .composite_branches
                    .iter()
                    .filter(|(_, i)| i.kind == "strategy" && !i.branches.is_empty())
                    .map(|(id, i)| (*id, i.clone()))
                    .collect();
                for (id, info) in strats {
                    if let Some((node, handle)) = self.build_strategy_n(&info.branches) {
                        self.graph.replace_node(NodeId(id), node);
                        self.strategies.push((NodeId(id), handle));
                    }
                }
                self.sel_set.clear();
                // A load abandons any group-editing recursion (the stack held the old document).
                self.edit_stack.clear();
                self.enter_request = None;
                self.iface_selected = false;
                self.rebuild_after_edit();
                self.undo_stack.clear();
                self.redo_stack.clear();
                self.io_status = Some(format!("loaded ← {}", self.graph_path));
            }
            Err(e) => self.io_status = Some(format!("load failed: {e:?}")),
        }
    }

    /// Duplicate a node (same type + config), placed beside the original — Ctrl+D.
    pub fn duplicate_node(&mut self, id: NodeId) {
        // Composites carry no serde config, so the factory path below can't rebuild them — route
        // them through their CompositeInfo instead (one Compound: rebuild + placement).
        if self.composite_branches.contains_key(&id.0) {
            let mut made = None;
            self.batched(|app| {
                if let Some(nid) = app.duplicate_composite(id.0) {
                    let pos = app.layout.rects[id.0].min + egui::vec2(28.0, 28.0);
                    app.manual_pos.insert(nid.0, pos);
                    app.push_edit(history::EditAction::MoveNode {
                        id: nid.0,
                        before: None,
                        after: (pos.x, pos.y),
                    });
                    made = Some(nid);
                }
            });
            match made {
                Some(nid) => {
                    self.relayout();
                    self.sel_set.clear();
                    self.sel_set.insert(nid.0);
                    self.selected = Some(nid);
                }
                None => self.edit_error = Some("couldn't duplicate composite".into()),
            }
            return;
        }
        let Some((type_id, cfg)) = self
            .graph
            .node(id)
            .map(|n| (n.node_type().to_string(), n.to_json()))
        else {
            return;
        };
        // Add + place as ONE undo step, and record the offset so it survives redo.
        let mut made = None;
        self.batched(|app| {
            let new_id = if cfg.is_null() {
                app.add_node_from_catalog(&type_id)
            } else {
                app.add_node_with_config(&type_id, cfg)
                    .or_else(|| app.add_node_from_catalog(&type_id))
            };
            if let Some(nid) = new_id {
                let pos = app.layout.rects[id.0].min + egui::vec2(28.0, 28.0);
                app.manual_pos.insert(nid.0, pos);
                app.push_edit(history::EditAction::MoveNode {
                    id: nid.0,
                    before: None,
                    after: (pos.x, pos.y),
                });
                made = Some(nid);
            }
        });
        match made {
            Some(nid) => {
                self.relayout();
                // Select ONLY the copy (not the original too) so the next edit acts on it.
                self.sel_set.clear();
                self.sel_set.insert(nid.0);
                self.selected = Some(nid);
            }
            None => self.edit_error = Some(format!("can't duplicate `{type_id}` (no factory)")),
        }
    }

    /// The world position at the centre of the current viewport. Palette adds land here (they have
    /// no cursor context, unlike the Shift+A / right-click add which uses `last_cursor_world`).
    pub(crate) fn view_center_world(&self) -> egui::Pos2 {
        ((self.canvas_size * 0.5 - self.camera.pan) / self.camera.zoom).to_pos2()
    }

    /// Place a just-added node in the current view (else auto-layout drops it at the graph origin,
    /// off-screen). Anti-stacks successive adds and records the placement so undo/redo restores it.
    /// Call inside a `batched` block so it coalesces with the AddNode into one undo step.
    pub(crate) fn place_in_view(&mut self, id: NodeId) {
        let k = (id.0 % 6) as f32;
        let pos = self.view_center_world() + egui::vec2(k * 22.0, k * 18.0);
        self.manual_pos.insert(id.0, pos);
        self.push_edit(history::EditAction::MoveNode {
            id: id.0,
            before: None,
            after: (pos.x, pos.y),
        });
    }

    /// Create a feedback pair of the palette's chosen element type, probing a zero-ish initial
    /// value through the type's deserializer (numeric/bool types work; others are refused).
    pub(crate) fn add_feedback_ui(&mut self) {
        let elem: &'static str = Box::leak(self.palette_elem.clone().into_boxed_str());
        let Some(de) = self.graph.registry().deserializer(elem) else {
            self.edit_error = Some(format!(
                "`{elem}` has no deserializer — can't seed feedback"
            ));
            return;
        };
        let Some((initial, initial_json)) = [
            serde_json::json!(0.0),
            serde_json::json!(0),
            serde_json::json!(false),
        ]
        .into_iter()
        .find_map(|j| de(&j).map(|v| (v, j))) else {
            self.edit_error = Some(format!("couldn't build an initial `{elem}` value"));
            return;
        };
        let ty = octans_core::TypeSpec::scalar(elem);
        let (reader, writer) = self.graph.add_feedback(ty, initial);
        self.push_edit(history::EditAction::Feedback {
            reader: reader.0,
            writer: writer.0,
            elem: elem.to_string(),
            initial: initial_json,
            added: true,
        });
        self.rebuild_after_edit();
    }

    /// Reset the camera so the whole graph fits the canvas — F.
    pub(crate) fn fit_view(&mut self) {
        let mut bounds: Option<egui::Rect> = None;
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let r = self.layout.rects[vn.id.0];
            bounds = Some(bounds.map_or(r, |b| b.union(r)));
        }
        let Some(b) = bounds else {
            return;
        };
        let avail = self.canvas_size.max(egui::vec2(200.0, 200.0));
        let zoom = (((avail.x - 80.0) / b.width().max(1.0))
            .min((avail.y - 80.0) / b.height().max(1.0)))
        .clamp(0.2, 1.5);
        self.camera.zoom = zoom;
        self.camera.pan = egui::vec2(40.0, 40.0) - b.min.to_vec2() * zoom;
    }

    /// Recompile the engine after a change that doesn't alter the graph's *shape* (e.g. a param
    /// edit — ports/edges unchanged), preserving view/layout/selection and the tick counter.
    pub(crate) fn recompile(&mut self) {
        match Mira::compile(&self.graph) {
            Ok(m) => {
                self.engine = Some(m);
                self.compile_error = None;
            }
            Err(e) => {
                self.engine = None;
                self.compile_error = Some(format!("{e:?}"));
            }
        }
    }

    /// Recompute auto-layout, then apply any manual node positions on top (so dragged nodes stay
    /// put across edits while new/untouched nodes auto-place).
    pub(crate) fn relayout(&mut self) {
        let mut sizes = self.refresh_containers();
        // Collapsed plain nodes shrink to a header bar; previewed nodes reserve a preview strip.
        for vn in &self.view.nodes {
            if vn.dead {
                continue;
            }
            let id = vn.id.0;
            if self.containers.contains_key(&id) {
                continue; // containers own their size
            }
            if vn.label == "octans.core.reroute" {
                // Reroutes render as a small Blender-style dot. Wide enough that the pins land at
                // the left/right edges and the centre stays free to grab-and-move the node.
                sizes.insert(id, (40.0, 18.0));
            } else if vn.label == octans_core::GROUP_INPUT_TYPE
                || vn.label == octans_core::GROUP_OUTPUT_TYPE
            {
                // Group I/O nodes get a trailing grey "virtual" socket (like Blender's empty
                // socket): reserve one extra pin row below the exposed side so a wire dropped on
                // it adds a new port named after the other endpoint.
                let exposed = if vn.label == octans_core::GROUP_INPUT_TYPE {
                    vn.outputs.len()
                } else {
                    vn.inputs.len()
                };
                sizes.insert(
                    id,
                    (
                        layout::NODE_W,
                        layout::TITLE_H + (exposed as f32 + 1.0) * layout::PIN_ROW + layout::PAD,
                    ),
                );
            } else if self.node_collapsed.contains(&id) {
                sizes.insert(id, (layout::NODE_W, layout::TITLE_H + 6.0));
            } else {
                // Reserve a row per on-node value field (Blender shows editable values on the
                // node) + the preview strip if pinned.
                let params = self.node_scalar_params(id).len() as f32;
                let preview = if self.previewed.contains(&id) {
                    78.0
                } else {
                    0.0
                };
                if params > 0.0 || preview > 0.0 {
                    let base = layout::node_height(vn);
                    sizes.insert(
                        id,
                        (layout::NODE_W, base + preview + params * layout::PIN_ROW),
                    );
                }
            }
        }
        self.layout = layout::layout_with(&self.view, &sizes);
        for (id, pos) in &self.manual_pos {
            if let Some(r) = self.layout.rects.get_mut(*id) {
                *r = egui::Rect::from_min_size(*pos, r.size());
            }
        }
    }

    /// Remove a node (tombstone — keeps other NodeIds stable), recording the edit, and recompile.
    /// Feedback ends delete as a PAIR (reader+writer+portal), recorded as a Feedback edit.
    pub(crate) fn delete_node(&mut self, id: NodeId) {
        // Group Input / Output are a zone's interface — structural, always present (they may have
        // zero ports, but can't be deleted, or there'd be no way to bring them back).
        if self.graph.node(id).is_some_and(|n| {
            matches!(
                n.node_type(),
                octans_core::GROUP_INPUT_TYPE | octans_core::GROUP_OUTPUT_TYPE
            )
        }) {
            self.edit_error =
                Some("Group Input/Output are the zone's interface — they can't be deleted".into());
            return;
        }
        if let Some((reader, writer, ty, initial)) = self
            .graph
            .feedback_details(id)
            .map(|(r, w, t, v)| (r, w, t.clone(), v.clone()))
        {
            let initial_json = self
                .graph
                .registry()
                .serializer(ty.id)
                .and_then(|ser| ser(&initial))
                .unwrap_or(serde_json::Value::Null);
            self.graph.remove_feedback(id);
            self.sel_set.remove(&reader.0);
            self.sel_set.remove(&writer.0);
            if self.selected == Some(reader) || self.selected == Some(writer) {
                self.selected = None;
            }
            self.push_edit(history::EditAction::Feedback {
                reader: reader.0,
                writer: writer.0,
                elem: ty.id.to_string(),
                initial: initial_json,
                added: false,
            });
            self.rebuild_after_edit();
            return;
        }
        let edges: Vec<history::EdgeRec> = self
            .graph
            .edges()
            .filter(|e| e.from == id || e.to == id)
            .map(|e| {
                (
                    e.from.0,
                    e.from_port.to_string(),
                    e.to.0,
                    e.to_port.to_string(),
                )
            })
            .collect();
        let pos = self.manual_pos.get(&id.0).map(|p| (p.x, p.y));

        // Composites carry no serde config, so a plain DeleteNode couldn't restore them on undo,
        // and their composite_branches/strategies bookkeeping must be dropped too (else a later
        // template edit resurrects the tombstoned slot). Route them to a composite-aware delete.
        if let Some(info) = self.composite_branches.get(&id.0).cloned() {
            self.push_edit(history::EditAction::DeleteComposite {
                id: id.0,
                info,
                edges,
                pos,
            });
            self.graph.remove_node(id);
            self.manual_pos.remove(&id.0);
            self.strategies.retain(|(n, _)| n.0 != id.0);
            self.composite_branches.remove(&id.0);
            self.sel_set.remove(&id.0);
            self.collapsed.remove(&id.0);
            self.branch_tab_of.remove(&id.0);
            if self.selected == Some(id) {
                self.selected = None;
            }
            self.rebuild_after_edit();
            return;
        }

        let Some((type_id, config)) = self
            .graph
            .node(id)
            .map(|n| (n.node_type().to_string(), n.to_json()))
        else {
            return;
        };
        self.push_edit(history::EditAction::DeleteNode {
            id: id.0,
            type_id,
            config,
            edges,
            pos,
        });

        self.graph.remove_node(id);
        self.manual_pos.remove(&id.0);
        self.sel_set.remove(&id.0);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.rebuild_after_edit();
    }

    /// Toggle mute (bypass) on the current selection — each node flips independently, recorded as
    /// one undo step. Muting is live (no recompile) unless the graph was invalid.
    pub(crate) fn toggle_mute_selected(&mut self) {
        let targets: Vec<usize> = if !self.sel_set.is_empty() {
            self.sel_set.iter().copied().collect()
        } else if let Some(sel) = self.selected {
            vec![sel.0]
        } else {
            return;
        };
        // Skip tombstones/composites-are-fine; muting a container bypasses the whole group.
        let actions: Vec<history::EditAction> = targets
            .into_iter()
            .filter(|&id| {
                self.graph
                    .node(NodeId(id))
                    .map(|n| n.node_type() != octans_core::TOMBSTONE_TYPE)
                    .unwrap_or(false)
            })
            .map(|id| history::EditAction::SetMuted {
                id,
                muted: !self.graph.is_muted(NodeId(id)),
            })
            .collect();
        match actions.len() {
            0 => {}
            1 => {
                let a = actions.into_iter().next().unwrap();
                if let history::EditAction::SetMuted { id, muted } = &a {
                    self.graph.set_muted(NodeId(*id), *muted);
                }
                if self.compile_error.is_some() {
                    self.recompile();
                }
                self.push_edit(a);
            }
            _ => {
                for a in &actions {
                    if let history::EditAction::SetMuted { id, muted } = a {
                        self.graph.set_muted(NodeId(*id), *muted);
                    }
                }
                if self.compile_error.is_some() {
                    self.recompile();
                }
                self.push_edit(history::EditAction::Compound(actions));
            }
        }
    }

    /// Connect two ports (replacing any existing wire into the target), validating first so a
    /// rejected wire doesn't drop the old one. Recompiles on success; records `edit_error` on
    /// failure. Returns whether the graph changed.
    pub(crate) fn try_connect(
        &mut self,
        from: NodeId,
        from_port: &str,
        to: NodeId,
        to_port: &str,
    ) -> bool {
        match self.graph.can_connect(from, from_port, to, to_port) {
            Ok(()) => {
                let replaced: Vec<(usize, String)> = self
                    .graph
                    .edges()
                    .filter(|e| e.to == to && e.to_port == to_port)
                    .map(|e| (e.from.0, e.from_port.to_string()))
                    .collect();
                self.graph.disconnect_input(to, to_port);
                let _ = self.graph.connect(from, from_port, to, to_port);
                self.push_edit(history::EditAction::Connect {
                    from: from.0,
                    from_port: from_port.to_string(),
                    to: to.0,
                    to_port: to_port.to_string(),
                    replaced,
                });
                self.edit_error = None;
                self.rebuild_after_edit();
                true
            }
            Err(e) => {
                self.edit_error = Some(format!("{e:?}"));
                false
            }
        }
    }

    /// Per-node last-tick latency, index-aligned with `NodeId.0` (for the schedule/critical-path).
    /// All zero when the graph doesn't currently compile.
    pub(crate) fn latencies(&self) -> Vec<Duration> {
        match &self.engine {
            Some(e) => (0..self.view.nodes.len())
                .map(|i| e.profile().node(NodeId(i)).last)
                .collect(),
            None => vec![Duration::ZERO; self.view.nodes.len()],
        }
    }

    /// Re-derive the view/layout from the (edited) graph and recompile the engine. The graph stays
    /// editable even when invalid: on a compile error we drop the engine and surface the message,
    /// rather than refusing the edit. Resets per-tick display state (a new engine has no history).
    pub(crate) fn rebuild_after_edit(&mut self) {
        self.body_cache.clear();
        self.view = model::ViewGraph::from_graph(&self.graph);
        self.relayout();
        self.recompile();
        self.param_edit = None;
        self.run = RunState::Stopped;
        self.accumulator = 0.0;
        self.tick_count = 0;
        self.last_tick = None;
        self.values.clear();
        self.history.clear();
        self.textures.clear();
        self.tune_results.clear();
        if self.selected.map(|n| n.0 >= self.graph.node_count()) == Some(true) {
            self.selected = None;
        }
    }

    /// Rebuild everything for a fresh scene.
    pub fn set_scene(&mut self, kind: SceneKind) {
        let scene = kind.build();
        self.view = model::ViewGraph::from_graph(&scene.graph);
        self.manual_pos.clear();
        self.graph = scene.graph;
        self.engine = Some(scene.engine);
        self.compile_error = None;
        self.strategies = scene.strategies;
        self.templates = scene.templates;
        self.private_bodies.clear();
        self.migrate_templates_to_group_io();
        self.group_frames = scene.frames;
        self.composite_branches = scene.composites;
        self.template_counter = self.templates.len();
        self.body_cache.clear();
        self.relayout();
        self.scene_kind = kind;
        self.run = RunState::Stopped;
        self.accumulator = 0.0;
        self.tick_count = 0;
        self.last_tick = None;
        self.log.clear();
        self.camera = Camera::default();
        self.selected = None;
        self.values.clear();
        self.history.clear();
        self.textures.clear();
        self.tune_results.clear();
        self.tune_run = None;
        self.param_edit = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.sel_set.clear();
        self.body_sel = None;
        self.body_param_edit = None;
        self.collapsed.clear();
        self.branch_tab_of.clear();
        // A scene switch abandons any group-editing recursion (the stack holds the OLD document).
        self.edit_stack.clear();
        self.enter_request = None;
        self.iface_selected = false;
        // Per-node editor state is keyed by NodeId — it must NOT bleed into the new scene.
        self.node_collapsed.clear();
        self.previewed.clear();
        self.node_colors.clear();
        self.node_labels.clear();
        self.cut_stroke.clear();
        self.pending_wire = None;
        self.wire_grab = None;
        self.box_sel = None;
        self.find_query.clear();
    }

    /// Fold one tick's results into the panels' state.
    pub fn ingest_tick(&mut self, tick: Tick) {
        self.log.extend(tick.diagnostics.iter().cloned());

        // Capture this tick's outputs (Arc clones — cheap) and append numeric history.
        self.values.clear();
        for (id, port, val) in tick.outputs() {
            self.values.insert((id.0, port), val.clone());
            if let Some(comps) = inspector::scalar_components(val) {
                let h = self.history.entry((id.0, port)).or_default();
                h.push_back(comps);
                while h.len() > 120 {
                    h.pop_front();
                }
            }
        }

        let faulted = tick.faults.iter().map(|f| f.node).collect();
        let skipped = tick.skipped.iter().copied().collect();
        self.last_tick = Some(TickSnapshot {
            latency: tick.latency,
            faulted,
            skipped,
            fault_msgs: tick.faults.clone(),
        });
        self.tick_count += 1;
    }

    fn help_window(&mut self, ctx: &egui::Context) {
        if !self.show_help {
            return;
        }
        let mut open = true;
        egui::Window::new("help — controls")
            .open(&mut open)
            .default_width(360.0)
            .show(ctx, |ui| {
                for (k, v) in [
                    ("click node", "select → 🔧 properties panel (params, sockets, live outputs)"),
                    ("shift+click nodes", "multi-select → capture as template (palette)"),
                    ("drag node", "move it (position survives edits)"),
                    ("drag background / scroll", "pan / zoom · F fits the graph"),
                    ("drag output pin → input pin", "connect (type-checked)"),
                    ("right-click input pin", "disconnect"),
                    ("Shift+A / right-click canvas", "add menu: category submenus (Blender-style), type to search"),
                    ("drag a wire into empty space", "link-drag search: opens a type-filtered add menu and auto-wires the new node (works from an output OR an input)"),
                    ("Shift+drag / B then drag", "box-select nodes (Shift extends, B replaces, Ctrl subtracts)"),
                    ("Ctrl+right-drag / K", "knife: cut every wire the stroke crosses (K arms a left-drag knife)"),
                    ("Alt+right-drag node→node", "lazy-connect: auto-wire the two nodes' first matching ports"),
                    ("Ctrl+Shift+click node", "link to viewer: pin its output preview + open 🔧 (repeat to unpin)"),
                    ("G grab · X/Y lock", "move the selection with the keyboard; click/Enter commits, Esc cancels"),
                    ("double-click / F2", "rename the node inline"),
                    ("L linked · Ctrl+X dissolve", "select the connected island · delete but heal the through-wire"),
                    ("Ctrl+drag a node", "snap its position to the grid"),
                    ("align tools (🔧, 2+ selected)", "align left/right/top/bottom · distribute evenly"),
                    ("F make-links", "connect the selected nodes left→right by matching type"),
                    ("Ctrl+C / Ctrl+V", "copy / paste the selected subgraph (keeps internal wiring) at the cursor"),
                    ("Shift+D", "duplicate the selection (internal wiring preserved)"),
                    ("Ctrl+J frame", "wrap the selection in a labeled annotation box"),
                    ("Ctrl+G group", "capture the selection as a reusable group template"),
                    ("composite containers", "loops/switches/groups are BOXES: branch tabs (● = ran last tick), body drawn inside; click an inner node to edit its template in 🔧"),
                    ("Tab / ↳ / double-click", "ENTER the group/loop — the whole view recurses into its body (Blender-style); edit it with every normal tool"),
                    ("breadcrumb / Tab / Esc", "climb back out; on exit the edited body is written to the template (undoable) and every composite using it rebuilds"),
                    ("click a ⇥ in/out marker", "inside a body: edit the loop/branch INTERFACE — rename / add / remove its in & out ports (renames migrate the parent's wires)"),
                    ("▾ / ▸ on a composite", "collapse to a plain node / expand the container"),
                    ("♻ sync (zones list)", "re-capture a frame's nodes into its template and rebuild every composite using it (one undo step); ➕/➖ adjust membership"),
                    ("Esc", "close fullscreen/add menu · clear selection"),
                    ("Delete", "delete the selected node"),
                    ("Ctrl+D", "duplicate the selected node"),
                    ("Ctrl+Z / Ctrl+Shift+Z", "undo / redo"),
                    ("🎨 palette", "add nodes plain, configure after in 🔧 (Blender-style); ➕ blank ▣ group / 🔁 loop / 🔀 switch / ⚖ strategy / ∥ map need no template"),
                    ("▣ group", "a group is ONE movable node — Tab opens it; 🔧 has an interface editor to add/rename/remove its inputs & outputs"),
                    ("drop node onto a container", "absorbs it into that loop/switch/group's body (rewire inside via ⛶); one undo"),
                    ("drop node onto a wire", "splices it inline: from→node→to (one undo)"),
                    ("M mute/bypass", "🔇 skip the node — its output takes the first type-matched input, so you A/B a stage live (dashed slash on canvas)"),
                    ("H collapse", "collapse plain node(s) to a header bar (hides unconnected sockets); collapses containers too"),
                    ("P preview", "toggle an inline last-tick output preview on the node body"),
                    ("edit unconnected socket", "type/drag the value right on the node (Blender-style) — no need to open 🔧"),
                    ("Ctrl+F find", "select every node whose name/label matches, and frame them"),
                    ("🔧 label + color", "rename a node and give it a color tag (Blender node colors)"),
                    ("🧹 tidy", "re-run auto-layout and fit the view"),
                    ("minimap (bottom-right)", "overview of the whole graph + viewport rect; click/drag to pan there"),
                    ("🔁 loop count socket", "the loop's `count` is a wired input — drive iterations from upstream, or type it on the node"),
                    ("status bar", "node/wire/selection counts, zoom, tick latency, fault/skip tallies, ready/error state"),
                    ("🔧 properties", "EVERYTHING is editable: schema widgets (lists get ➕/✕/↑), loop iterations, branch add/remove/swap, gather/switch type & arity, feedback type + initial, LogFmt fields"),
                    ("group frames", "instantiated templates draw a labeled frame; 'peek inside' previews a template's body"),
                    ("🔀 branch switch", "select a branch-switch node → inspector shows its branches as TABS; the `select` socket picks which runs"),
                    ("➕ feedback", "z⁻¹ pair (dashed purple arc): reader emits last tick's written value; delete either end removes the pair"),
                    ("🔁 loop", "multi-value repeat zone: in/out boundaries pair by name-order; place a loop_index node inside for the iteration"),
                    ("Pyxis panel", "live A/B variants + ⏱ Tune benchmarks them on this machine"),
                    ("File menu", "save / load everything: graph + layout + templates + zones + composites (loops/switches/maps/strategies rebuild from their templates)"),
                    ("scene: branches", "demo — a BranchSwitch flips invert/blur every 4 ticks; open it fullscreen to watch the ● move"),
                    ("scene: loops", "demo — fib repeat zone, loop_index accumulator, a z⁻¹ counter, and a `fib` zone frame to edit + ♻ sync"),
                ] {
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{k:<26}"));
                        ui.weak(v);
                    });
                }
                ui.separator();
                ui.strong("keys (Blender-style)");
                for b in &self.keymap {
                    let chord = format!(
                        "{}{}{}{:?}",
                        if b.ctrl { "Ctrl+" } else { "" },
                        if b.shift { "Shift+" } else { "" },
                        if b.alt { "Alt+" } else { "" },
                        b.key
                    );
                    ui.horizontal(|ui| {
                        ui.monospace(format!("{chord:<26}"));
                        ui.weak(b.desc);
                    });
                }
                ui.small(
                    "the keymap is data (keymap.rs) — a runtime keybind editor over it is \
                     planned",
                );
            });
        if !open {
            self.show_help = false;
        }
    }

    fn toolbar_ui(&mut self, ui: &mut egui::Ui) {
        let mut do_save = false;
        let mut do_load = false;
        let mut do_export = false;
        ui.horizontal(|ui| {
            ui.menu_button("File", |ui| {
                ui.horizontal(|ui| {
                    ui.label("path");
                    ui.text_edit_singleline(&mut self.graph_path);
                });
                if ui.button("💾 Save").clicked() {
                    do_save = true;
                    ui.close_menu();
                }
                if ui.button("📂 Load").clicked() {
                    do_load = true;
                    ui.close_menu();
                }
                if ui
                    .button("🦀 Export Rust")
                    .on_hover_text("emit builder source for this graph (Canopus path)")
                    .clicked()
                {
                    do_export = true;
                    ui.close_menu();
                }
            });
            ui.separator();
            if ui
                .add_enabled(!self.undo_stack.is_empty(), egui::Button::new("↩"))
                .on_hover_text("undo (Ctrl+Z)")
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(!self.redo_stack.is_empty(), egui::Button::new("↪"))
                .on_hover_text("redo (Ctrl+Shift+Z)")
                .clicked()
            {
                self.redo();
            }
            ui.separator();
            if ui
                .selectable_label(self.run == RunState::Playing, "▶ Play")
                .clicked()
            {
                self.run = RunState::Playing;
            }
            if ui.button("⏭ Step").clicked() {
                self.run = RunState::Stepping;
            }
            if ui.button("⏹ Stop").clicked() {
                self.run = RunState::Stopped;
            }
            ui.separator();
            ui.add(egui::Slider::new(&mut self.tick_hz, 0.5..=120.0).text("Hz"));
            ui.separator();
            ui.label(format!("tick {}", self.tick_count));
            if let Some(t) = &self.last_tick {
                ui.label(format!("· {:.2} ms", t.latency.as_secs_f64() * 1e3));
                if !t.faulted.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(240, 90, 90),
                        format!("⚠ {} faulted", t.faulted.len()),
                    );
                }
                if !t.skipped.is_empty() {
                    ui.colored_label(
                        egui::Color32::from_rgb(200, 200, 120),
                        format!("⤳ {} skipped", t.skipped.len()),
                    );
                }
            }
            ui.separator();

            let mut kind = self.scene_kind;
            egui::ComboBox::from_label("scene")
                .selected_text(kind.label())
                .show_ui(ui, |ui| {
                    for k in SceneKind::ALL {
                        ui.selectable_value(&mut kind, k, k.label());
                    }
                });
            if kind != self.scene_kind {
                self.set_scene(kind);
            }

            ui.separator();
            ui.checkbox(&mut self.show_latency_overlay, "latency overlay");
            ui.toggle_value(&mut self.show_palette, "🎨 palette");
            ui.toggle_value(&mut self.show_viewport, "🧊 3D");
            if ui
                .button("🧹 tidy")
                .on_hover_text("auto-layout the graph (clears manual positions)")
                .clicked()
            {
                self.tidy_layout();
            }
            ui.toggle_value(&mut self.show_help, "❓");
            if let Some(err) = &self.compile_error {
                ui.separator();
                ui.colored_label(
                    egui::Color32::from_rgb(240, 90, 90),
                    format!("⚠ won't compile: {err}"),
                );
            }
            if let Some(err) = &self.edit_error {
                ui.separator();
                ui.colored_label(egui::Color32::from_rgb(230, 170, 70), format!("✗ {err}"));
            }
            if let Some(status) = &self.io_status {
                ui.separator();
                ui.weak(status);
            }
        });
        if do_save {
            self.save_graph();
        }
        if do_load {
            self.load_graph();
        }
        if do_export {
            self.export_rust();
        }
    }
}

impl eframe::App for OctansApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.themed {
            crate::theme::apply(ctx);
            self.themed = true;
        }
        // Advance the engine.
        let dt = ctx.input(|i| i.stable_dt);
        let n = ticks_to_run(self.run, self.tick_hz, dt, &mut self.accumulator);
        for _ in 0..n {
            let tick = {
                let Some(engine) = self.engine.as_mut() else {
                    self.run = RunState::Stopped;
                    break;
                };
                engine.run_tick(&self.graph)
            };
            self.ingest_tick(tick);
        }
        if self.run == RunState::Stepping {
            self.run = RunState::Stopped;
        }

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| self.toolbar_ui(ui));
        if !self.edit_stack.is_empty() {
            egui::TopBottomPanel::top("breadcrumb").show(ctx, |ui| self.breadcrumb_ui(ui));
        }
        egui::TopBottomPanel::bottom("statusbar").show(ctx, |ui| self.status_bar_ui(ui));
        egui::TopBottomPanel::bottom("log")
            .resizable(true)
            .default_height(160.0)
            .show(ctx, |ui| self.log_ui(ui));
        if self.show_right_panel {
            egui::SidePanel::right("properties")
                .resizable(true)
                .default_width(340.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(
                            &mut self.right_tab,
                            RightTab::Properties,
                            "🔧 properties",
                        );
                        ui.selectable_value(&mut self.right_tab, RightTab::Profiler, "⏱ profiler");
                    });
                    ui.separator();
                    match self.right_tab {
                        RightTab::Properties => self.properties_ui(ui, ctx),
                        RightTab::Profiler => self.profiler_ui(ui),
                    }
                });
        }
        egui::SidePanel::left("schedule")
            .resizable(true)
            .default_width(240.0)
            .show(ctx, |ui| {
                self.autotuner_ui(ui);
                self.schedule_ui(ui);
            });
        egui::CentralPanel::default().show(ctx, |ui| self.canvas_ui(ui));
        // A running tune is a modal (blocks background input so a click can't skew the benchmark).
        self.tune_modal(ctx);
        self.palette_window(ctx);
        self.viewport_window(ctx);
        self.add_menu_window(ctx);
        self.wire_menu_window(ctx);
        self.help_window(ctx);
        self.find_window(ctx);
        // Enter a composite (Tab / ⛶ / double-click) — deferred so it runs outside the panels.
        if let Some(id) = self.enter_request.take() {
            self.enter_composite(id);
        }

        // Everything keyboard goes through the data-driven, Blender-flavored keymap (see
        // keymap.rs; a runtime keybind editor over the same table is planned).
        self.handle_keys(ctx);

        // While playing, repaint CONTINUOUSLY (monitor rate) and let `ticks_to_run` pace the
        // actual ticks against real frame time via its accumulator. Scheduling one repaint per
        // tick-period instead (request_repaint_after) made playback lurch — the OS timer is
        // coarse and each wake ran a single tick, so 10 Hz looked like 10 discrete jolts/sec.
        // Continuous repaint spreads the ticks smoothly across frames. Stopped/stepping stays
        // reactive (no repaint requested → egui idles).
        if self.run == RunState::Playing {
            ctx.request_repaint();
        }

        // Dev/CI capture: render a few frames, grab the framebuffer, write a PNG, then close.
        self.tick_screenshot(ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_to_run_state_machine() {
        let mut acc = 0.0;
        assert_eq!(ticks_to_run(RunState::Stopped, 10.0, 1.0, &mut acc), 0);
        assert_eq!(ticks_to_run(RunState::Stepping, 10.0, 1.0, &mut acc), 1);

        acc = 0.0;
        // 10 Hz, 0.25 s elapsed → 2 ticks, 0.05 s carried.
        assert_eq!(ticks_to_run(RunState::Playing, 10.0, 0.25, &mut acc), 2);
        assert!((acc - 0.05).abs() < 1e-6);
        // tiny dts accumulate rather than dropping ticks
        acc = 0.0;
        assert_eq!(ticks_to_run(RunState::Playing, 10.0, 0.04, &mut acc), 0);
        assert_eq!(ticks_to_run(RunState::Playing, 10.0, 0.07, &mut acc), 1);
    }

    #[test]
    fn log_ring_caps_and_drops_oldest() {
        let mut r = LogRing::new(3);
        for tick in 0..5u64 {
            r.extend([Diagnostic {
                level: octans_core::LogLevel::Info,
                source: "t".into(),
                message: "m".into(),
                tick,
            }]);
        }
        assert_eq!(r.len(), 3);
        assert_eq!(r.iter().next().unwrap().tick, 2); // 0 and 1 dropped
        r.clear();
        assert!(r.is_empty());
    }
}
