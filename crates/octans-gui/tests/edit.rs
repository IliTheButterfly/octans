//! The add-node editing semantics the GUI relies on: appending a catalog node and recompiling.
//! (The `OctansApp` itself needs an egui context, so we exercise the graph-level behavior here.)

use octans_core::{Catalog, Mira};
use octans_gui::scene::SceneKind;
use octans_nodes::register_std_catalog;

#[test]
fn adding_a_node_with_an_unconnected_input_still_compiles() {
    let mut cat = Catalog::new();
    register_std_catalog(&mut cat);
    let mut scene = SceneKind::Diagnostics.build();

    // Adding a source (a camera has no required inputs) keeps the graph compiling.
    scene
        .graph
        .add_boxed(cat.make("octans.std.synthetic_camera").unwrap());
    assert!(Mira::compile(&scene.graph).is_ok());

    // Adding a node whose required input is unconnected NO LONGER breaks the graph — the GUI keeps
    // the edit and the floating node simply skips at runtime (shown dimmed) until it's wired.
    scene
        .graph
        .add_boxed(cat.make("octans.std.threshold").unwrap());
    assert!(
        Mira::compile(&scene.graph).is_ok(),
        "a floating node with an unconnected input is a warning (skip), not a compile error"
    );
}
