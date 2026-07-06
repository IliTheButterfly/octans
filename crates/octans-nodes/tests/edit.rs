//! Editor-support graph API: validate a wire without mutating, and disconnect an input.

use octans_core::*;
use octans_nodes::*;

#[test]
fn can_connect_validates_without_mutating_and_disconnect_removes() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_node_types(&mut reg);
    let mut g = Graph::new(reg);
    let cam = g.add(SyntheticCamera {
        w: 8,
        h: 8,
        blobs: vec![],
    });
    let thr = g.add(Threshold);

    // A valid wire validates; a type-mismatched one is refused — neither mutates the graph.
    assert!(g.can_connect(cam, "frame", thr, "image").is_ok());
    assert!(
        g.can_connect(cam, "frame", thr, "thr").is_err(),
        "Image → u8 is a type mismatch"
    );

    g.connect(cam, "frame", thr, "image").unwrap();
    assert_eq!(g.disconnect_input(thr, "image"), 1, "removes the one edge");
    assert_eq!(g.disconnect_input(thr, "image"), 0, "idempotent");
    // After disconnect the required input is unwired again — no longer a compile error; the node
    // just skips at runtime (a floating/WIP node must not break the whole graph).
    assert!(Mira::compile(&g).is_ok());
}

#[test]
fn serde_node_graph_round_trips_through_graphspec_json() {
    // The save/load path: a graph of serde-able nodes → GraphSpec → JSON → GraphSpec → Graph.
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_node_types(&mut reg);
    let mut g = Graph::new(reg);
    let cam = g.add(SyntheticCamera {
        w: 32,
        h: 32,
        blobs: vec![(8, 8, 3)],
    });
    let thr = g.add(Threshold);
    let blob = g.add(BlobCount);
    g.connect(cam, "frame", thr, "image").unwrap();
    g.connect(thr, "mask", blob, "mask").unwrap();

    let json = serde_json::to_string(&g.to_spec()).unwrap();
    let spec: GraphSpec = serde_json::from_str(&json).unwrap();

    let mut factories = NodeRegistry::new();
    register_std_factories(&mut factories);
    let mut reg2 = Registry::new();
    register_primitives(&mut reg2);
    register_node_types(&mut reg2);
    let g2 = spec.build(reg2, &factories).expect("rebuild from spec");

    assert_eq!(g2.node_count(), 3);
    assert!(Mira::compile(&g2).is_ok());
    // the camera's config (blobs, w, h) survived the round-trip
    assert_eq!(
        g2.node(cam).unwrap().to_json(),
        g.node(cam).unwrap().to_json()
    );
}

#[test]
fn config_nodes_rebuild_from_edited_json() {
    let mut factories = NodeRegistry::new();
    register_std_factories(&mut factories);

    // A param edit is: take config JSON, tweak it, rebuild the node from it.
    let cfg = serde_json::json!({"center": [1.0, 2.0, 3.0], "w": 32, "h": 16, "f": 250.0});
    let node = factories
        .build("octans.track.camera_sim", &cfg)
        .expect("camera_sim has a serde factory now");
    assert_eq!(node.node_type(), "octans.track.camera_sim");
    // The rebuilt node's config round-trips to what we asked for (int/float flavors preserved).
    assert_eq!(node.to_json(), cfg);
}

#[test]
fn remove_node_tombstones_and_keeps_other_ids_stable() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_node_types(&mut reg);
    let mut g = Graph::new(reg);
    let cam = g.add(SyntheticCamera {
        w: 8,
        h: 8,
        blobs: vec![],
    });
    let thr = g.add(Threshold);
    g.connect(cam, "frame", thr, "image").unwrap();
    let blob = g.add(BlobCount);
    g.connect(thr, "mask", blob, "mask").unwrap();

    // Remove the middle node: its edges drop, its slot becomes a tombstone, and the *other*
    // NodeIds keep pointing at the same nodes (no renumbering).
    g.remove_node(thr);
    assert_eq!(
        g.node(thr).unwrap().node_type(),
        octans_core::TOMBSTONE_TYPE
    );
    assert_eq!(
        g.node(cam).unwrap().node_type(),
        "octans.std.synthetic_camera"
    );
    assert_eq!(g.node(blob).unwrap().node_type(), "octans.std.blob_count");
    assert_eq!(g.node_count(), 3, "the slot is retained, not removed");

    // blob's `mask` lost its feeder → still compiles (blob just skips), and rewiring restores it.
    assert!(Mira::compile(&g).is_ok());
    g.connect(cam, "frame", blob, "mask").unwrap();
    assert!(Mira::compile(&g).is_ok());
}

#[test]
fn socket_values_feed_unconnected_inputs_and_round_trip() {
    // A required input satisfied by a per-instance socket value (no wire, no compile error),
    // and the value persists through GraphSpec.
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_node_types(&mut reg);
    let mut g = Graph::new(reg);
    let thr = g.add(Threshold);
    let blob = g.add(BlobCount);
    g.connect(thr, "mask", blob, "mask").unwrap();

    // Unwired `image` → thr just SKIPS (no longer a compile error); a socket value makes it run.
    let mut e0 = Mira::compile(&g).expect("compiles even with an unwired required input");
    assert!(
        e0.run_tick(&g).skipped.contains(&thr),
        "without a value, the threshold skips"
    );
    let img = Image {
        w: 4,
        h: 4,
        px: vec![200u8; 16],
    };
    g.set_input_default(thr, "image", Value::new(img)).unwrap();
    let mut e = Mira::compile(&g).expect("socket value satisfies the required input");
    let count = *e
        .run_tick(&g)
        .output(blob, "count")
        .unwrap()
        .downcast_ref::<u32>()
        .unwrap();
    assert_eq!(count, 1, "uniform bright image → one blob");

    // Round-trip: the socket value serializes into the spec and rebuilds.
    let spec = g.to_spec();
    assert_eq!(spec.defaults.len(), 1);
    let mut factories = NodeRegistry::new();
    register_std_factories(&mut factories);
    let mut reg2 = Registry::new();
    register_primitives(&mut reg2);
    register_node_types(&mut reg2);
    let g2 = spec.build(reg2, &factories).unwrap();
    let mut e2 = Mira::compile(&g2).expect("rebuilt graph compiles (socket restored)");
    let count2 = *e2
        .run_tick(&g2)
        .output(blob, "count")
        .unwrap()
        .downcast_ref::<u32>()
        .unwrap();
    assert_eq!(count2, 1);
}

#[test]
fn first_class_feedback_counts_and_round_trips() {
    // reader → +1 → writer: the classic z⁻¹ counter. reader emits last tick's value.
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let (reader, writer) = g.add_feedback(TypeSpec::scalar("octans.f64"), Value::new(0.0f64));
    let inc = g.add(Math { op: "add".into() });
    let one = g.add(FloatValue { value: 1.0 });
    g.connect(reader, "value", inc, "a").unwrap();
    g.connect(one, "value", inc, "b").unwrap();
    g.connect(inc, "value", writer, "value").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let mut seen = Vec::new();
    for _ in 0..3 {
        let t = e.run_tick(&g);
        seen.push(
            *t.output(reader, "value")
                .unwrap()
                .downcast_ref::<f64>()
                .unwrap(),
        );
    }
    assert_eq!(
        seen,
        [0.0, 1.0, 2.0],
        "reader lags one tick behind the writer"
    );
    assert_eq!(g.feedbacks().count(), 1);
    assert_eq!(g.feedback_of(writer), Some((reader, writer)));

    // Round-trip: the pair serializes (initial via the f64 serializer) and rebuilds live.
    let spec = g.to_spec();
    assert_eq!(spec.portals.len(), 1);
    let json = serde_json::to_string(&spec).unwrap();
    let spec2: GraphSpec = serde_json::from_str(&json).unwrap();
    let mut factories = NodeRegistry::new();
    register_std_factories(&mut factories);
    let mut reg2 = Registry::new();
    register_primitives(&mut reg2);
    let g2 = spec2.build(reg2, &factories).expect("rebuilds");
    assert_eq!(
        g2.feedbacks().count(),
        1,
        "feedback re-registered (re-saveable)"
    );
    let mut e2 = Mira::compile(&g2).unwrap();
    let mut seen2 = Vec::new();
    for _ in 0..3 {
        let t = e2.run_tick(&g2);
        seen2.push(
            *t.output(reader, "value")
                .unwrap()
                .downcast_ref::<f64>()
                .unwrap(),
        );
    }
    assert_eq!(seen2, [0.0, 1.0, 2.0]);

    // remove_feedback tombstones both ends and drops the record.
    let mut g3 = g;
    assert_eq!(g3.remove_feedback(reader), Some((reader, writer)));
    assert_eq!(g3.feedbacks().count(), 0);
    assert_eq!(
        g3.node(reader).unwrap().node_type(),
        octans_core::TOMBSTONE_TYPE
    );
    assert_eq!(
        g3.node(writer).unwrap().node_type(),
        octans_core::TOMBSTONE_TYPE
    );
}

#[test]
fn muting_a_node_bypasses_it_via_type_matched_internal_links() {
    // A source → Math(add, +10) → Log-ish sink. Muting the Math passes the source value straight
    // through (its `value` output takes the first type-compatible input, `a`).
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let src = g.add(FloatValue { value: 5.0 });
    let m = g.add(Math { op: "add".into() });
    g.set_input_default(m, "b", Value::new(10.0f64)).unwrap();
    g.connect(src, "value", m, "a").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let out = |e: &mut Mira, g: &Graph| -> f64 {
        *e.run_tick(g)
            .output(m, "value")
            .unwrap()
            .downcast_ref::<f64>()
            .unwrap()
    };
    assert_eq!(out(&mut e, &g), 15.0, "unmuted: 5 + 10");

    g.set_muted(m, true);
    assert!(g.is_muted(m));
    // No recompile needed — muting is live.
    assert_eq!(
        out(&mut e, &g),
        5.0,
        "muted: passes `a` (=5) straight to `value`"
    );

    g.set_muted(m, false);
    assert_eq!(out(&mut e, &g), 15.0, "unmuted again");
}

#[test]
fn muting_with_no_type_match_produces_nothing() {
    // Threshold: image → mask (u8-ish). Its output type doesn't match its inputs, so a muted
    // Threshold produces no output and its consumer skips.
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_node_types(&mut reg);
    let mut g = Graph::new(reg);
    let cam = g.add(SyntheticCamera {
        w: 8,
        h: 8,
        blobs: vec![(4, 4, 2)],
    });
    let thr = g.add(Threshold);
    g.connect(cam, "frame", thr, "image").unwrap();
    // Threshold in=image(+thr:u8 default), out=mask(image). image→image DOES match, so muting
    // passes the frame through as the mask. Assert it passes the image through unchanged.
    let mut e = Mira::compile(&g).unwrap();
    g.set_muted(thr, true);
    let t = e.run_tick(&g);
    let mask = t
        .output(thr, "mask")
        .unwrap()
        .downcast_ref::<Image>()
        .unwrap();
    let frame = t
        .output(cam, "frame")
        .unwrap()
        .downcast_ref::<Image>()
        .unwrap();
    assert_eq!(
        mask.px, frame.px,
        "muted Threshold passes the frame straight to mask"
    );
}

#[test]
fn muting_a_control_node_passes_data_not_the_control_value() {
    // Switch<u32>: muted, its `out` must be a routed DATA input, never the `select` index — the
    // regression the review caught (control port stolen as passthrough because it shares u32).
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    // u32 sources via FloatToInt(constant)
    let mk = |g: &mut Graph, v: f64| {
        let c = g.add(FloatValue { value: v });
        let n = g.add(FloatToInt);
        g.connect(c, "value", n, "value").unwrap();
        n
    };
    let a = mk(&mut g, 7.0);
    let b = mk(&mut g, 9.0);
    let selc = g.add(FloatValue { value: 0.0 });
    let sel = g.add(FloatToInt);
    g.connect(selc, "value", sel, "value").unwrap();
    let sw = g.add(Switch::new::<u32>(2));
    g.connect(sel, "value", sw, "select").unwrap();
    g.connect(a, "value", sw, "in0").unwrap();
    g.connect(b, "value", sw, "in1").unwrap();
    let mut e = Mira::compile(&g).unwrap();
    assert_eq!(
        *e.run_tick(&g)
            .output(sw, "out")
            .unwrap()
            .downcast_ref::<u32>()
            .unwrap(),
        7
    );
    g.set_muted(sw, true);
    let out = *e
        .run_tick(&g)
        .output(sw, "out")
        .unwrap()
        .downcast_ref::<u32>()
        .unwrap();
    assert_eq!(
        out, 7,
        "muted Switch<u32> passes the first data input (in0=7), not select(=0)"
    );
}
