//! Groups **as data**: a `BodySpec` lowers to a live `GroupTemplate` (via serde factories) that
//! instantiates, nests under `Map` (data-parallel), and under `Loop` (for-loops) — the whole
//! structural family, authored from data instead of Rust closures. This is the engine keystone
//! for editing groups/loops/parallel in the GUI.

use octans_core::*;
use octans_nodes::*;
use std::sync::Arc;

fn factories() -> Arc<NodeRegistry> {
    let mut f = NodeRegistry::new();
    register_std_factories(&mut f);
    Arc::new(f)
}

fn types() -> Registry {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    reg
}

/// A data-defined "affine" group: value → (×2) → (+10), boundary in `x`, out `y`.
fn affine_spec() -> BodySpec {
    serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.math.math", "config": { "op": "multiply" } },
            { "type": "octans.math.math", "config": { "op": "add" } },
            { "type": "octans.math.value", "config": { "value": 2.0 } },
            { "type": "octans.math.value", "config": { "value": 10.0 } },
        ],
        "edges": [
            { "from": 2, "from_port": "value", "to": 0, "to_port": "b" },
            { "from": 0, "from_port": "value", "to": 1, "to_port": "a" },
            { "from": 3, "from_port": "value", "to": 1, "to_port": "b" },
        ],
        "inputs":  [ { "name": "x", "node": 0, "port": "a" } ],
        "outputs": [ { "name": "y", "node": 1, "port": "value" } ],
    }))
    .unwrap()
}

#[test]
fn body_spec_lowers_and_instantiates_independently() {
    let tpl = GroupTemplate::from_spec("affine", affine_spec(), factories(), &types()).unwrap();

    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let src = g.add(FloatValue { value: 5.0 });
    // two independent instances of the same data template
    let g1 = g.add_group(&tpl).unwrap();
    let g2 = g.add_group(&tpl).unwrap();
    let (n1, p1) = g1.input("x");
    let (n2, p2) = g2.input("x");
    g.connect(src, "value", n1, p1).unwrap();
    g.connect(src, "value", n2, p2).unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t = e.run_tick(&g);
    let (o1, q1) = g1.output("y");
    let (o2, q2) = g2.output("y");
    assert_eq!(t.output(o1, q1).unwrap().downcast_ref::<f64>(), Some(&20.0));
    assert_eq!(t.output(o2, q2).unwrap().downcast_ref::<f64>(), Some(&20.0));
}

#[test]
fn body_spec_group_runs_under_map_and_loop() {
    let facs = factories();

    // Map over the data-defined group: [1,2,3] → [12, 14, 16] (x*2+10), in parallel lanes.
    let tpl = GroupTemplate::from_spec("affine", affine_spec(), facs.clone(), &types()).unwrap();
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let src = g.add(VecConst {
        items: vec![1.0f64, 2.0, 3.0],
    });
    let map = g.add(Map::group(&tpl));
    g.connect(src, "items", map, "x").unwrap();

    // Loop over the data-defined group: apply x*2+10 three times to 1 → ((1·2+10)·2+10)·2+10 = 78.
    let tpl2 = GroupTemplate::from_spec("affine", affine_spec(), facs, &types()).unwrap();
    let one = g.add(FloatValue { value: 1.0 });
    let lp = g.add(Loop::group(3, &tpl2));
    g.connect(one, "value", lp, "x").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t = e.run_tick(&g);

    let mapped = t.output(map, "y").unwrap().as_vector().unwrap();
    let vals: Vec<f64> = mapped
        .iter()
        .map(|v| *v.downcast_ref::<f64>().unwrap())
        .collect();
    assert_eq!(vals, [12.0, 14.0, 16.0]);

    assert_eq!(
        t.output(lp, "y").unwrap().downcast_ref::<f64>(),
        Some(&78.0)
    );
}

#[test]
fn from_spec_rejects_unknown_node_types_up_front() {
    let mut spec = affine_spec();
    spec.nodes[0].type_id = "octans.does.not_exist".into();
    match GroupTemplate::from_spec("bad", spec, factories(), &types()) {
        Err(BuildError::UnknownNodeType(t)) => assert_eq!(t, "octans.does.not_exist"),
        other => panic!("expected UnknownNodeType, got {:?}", other.map(|_| ())),
    }
}

#[test]
fn body_spec_serializes() {
    // The whole point: a group definition round-trips as JSON.
    let json = serde_json::to_string(&affine_spec()).unwrap();
    let back: BodySpec = serde_json::from_str(&json).unwrap();
    assert_eq!(back.nodes.len(), 4);
    assert_eq!(back.inputs[0].name, "x");
}

/// Two loop-through values, paired by sorted name: (a,b) → (a+b, a) — Fibonacci stepping.
/// (Boundary "a"↔"s", "b"↔"t" after sorting each side.)
fn fib_spec() -> BodySpec {
    serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.math.math", "config": { "op": "add" } }, // passA (b defaults 0)
            { "type": "octans.math.math", "config": { "op": "add" } }, // passB
            { "type": "octans.math.math", "config": { "op": "add" } }, // sum = a + b
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 2, "to_port": "a" },
            { "from": 1, "from_port": "value", "to": 2, "to_port": "b" },
        ],
        "inputs":  [ { "name": "a", "node": 0, "port": "a" },
                     { "name": "b", "node": 1, "port": "a" } ],
        "outputs": [ { "name": "s", "node": 2, "port": "value" },
                     { "name": "t", "node": 0, "port": "value" } ],
    }))
    .unwrap()
}

#[test]
fn multi_value_loop_threads_all_pairs() {
    let tpl = GroupTemplate::from_spec("fib", fib_spec(), factories(), &types()).unwrap();
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let (one_a, one_b) = (
        g.add(FloatValue { value: 1.0 }),
        g.add(FloatValue { value: 1.0 }),
    );
    let lp = g.add(Loop::group(3, &tpl));
    g.connect(one_a, "value", lp, "a").unwrap();
    g.connect(one_b, "value", lp, "b").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t = e.run_tick(&g);
    // (1,1) → (2,1) → (3,2) → (5,3)
    assert_eq!(t.output(lp, "s").unwrap().downcast_ref::<f64>(), Some(&5.0));
    assert_eq!(t.output(lp, "t").unwrap().downcast_ref::<f64>(), Some(&3.0));
}

#[test]
fn loop_index_feeds_the_iteration_number() {
    // acc' = acc + iteration; 5 iterations from 0 → 0+1+2+3+4 = 10.
    let spec: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [
            { "type": "octans.core.loop_index" },
            { "type": "octans.math.math", "config": { "op": "add" } },
        ],
        "edges": [
            { "from": 0, "from_port": "value", "to": 1, "to_port": "b" },
        ],
        "inputs":  [ { "name": "acc", "node": 1, "port": "a" } ],
        "outputs": [ { "name": "acc_out", "node": 1, "port": "value" } ],
    }))
    .unwrap();
    let tpl = GroupTemplate::from_spec("acc", spec, factories(), &types()).unwrap();
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let zero = g.add(FloatValue { value: 0.0 });
    let lp = g.add(Loop::group(5, &tpl));
    g.connect(zero, "value", lp, "acc").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t = e.run_tick(&g);
    assert_eq!(
        t.output(lp, "acc_out").unwrap().downcast_ref::<f64>(),
        Some(&10.0)
    );
}

#[test]
fn branch_switch_routes_whole_subgraphs_by_data() {
    // Two branches with the same boundary (x → y): ×2+10 (affine) vs x+iterations… keep it
    // simple: affine vs a plain passthrough-ish (+0) built from data.
    let pass: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ { "type": "octans.math.math", "config": { "op": "add" } } ],
        "edges": [],
        "inputs":  [ { "name": "x", "node": 0, "port": "a" } ],
        "outputs": [ { "name": "y", "node": 0, "port": "value" } ],
    }))
    .unwrap();
    let facs = factories();
    let affine = GroupTemplate::from_spec("affine", affine_spec(), facs.clone(), &types()).unwrap();
    let passthrough = GroupTemplate::from_spec("pass", pass, facs, &types()).unwrap();

    let sw = BranchSwitch::builder()
        .group("affine", &affine)
        .group("pass", &passthrough)
        .build();
    assert_eq!(sw.branch_names(), ["affine", "pass"]);

    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let x = g.add(FloatValue { value: 5.0 });
    let sel = g.add(Time); // tick 1, 2, 3… drives the branch choice
    let to_int = g.add(FloatToInt);
    let cmp = g.add(Compare {
        op: "greater".into(),
        epsilon: 1e-9,
    });
    let b2i = g.add(BoolToInt);
    let thr = g.add(FloatValue { value: 1.5 });
    let n = g.add(sw);
    g.connect(x, "value", n, "x").unwrap();
    // select = (tick > 1.5) as u32 → branch 0 on tick 1, branch 1 after
    g.connect(sel, "value", cmp, "a").unwrap();
    g.connect(thr, "value", cmp, "b").unwrap();
    g.connect(cmp, "value", b2i, "value").unwrap();
    g.connect(b2i, "value", n, "select").unwrap();
    let _ = to_int; // (unused helper)

    let mut e = Mira::compile(&g).unwrap();
    let t1 = e.run_tick(&g);
    assert_eq!(
        t1.output(n, "y").unwrap().downcast_ref::<f64>(),
        Some(&20.0),
        "tick 1 → branch 0 (affine): 5·2+10"
    );
    let t2 = e.run_tick(&g);
    assert_eq!(
        t2.output(n, "y").unwrap().downcast_ref::<f64>(),
        Some(&5.0),
        "tick 2 → branch 1 (pass): 5+0"
    );
}

#[test]
fn bool_switch_routes_by_bool() {
    // Same two branches, but selected by a bool: false → branch 0 (affine), true → branch 1 (pass).
    let pass: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ { "type": "octans.math.math", "config": { "op": "add" } } ],
        "edges": [],
        "inputs":  [ { "name": "x", "node": 0, "port": "a" } ],
        "outputs": [ { "name": "y", "node": 0, "port": "value" } ],
    }))
    .unwrap();
    let facs = factories();
    let affine = GroupTemplate::from_spec("affine", affine_spec(), facs.clone(), &types()).unwrap();
    let passthrough = GroupTemplate::from_spec("pass", pass, facs, &types()).unwrap();

    let sw = BoolSwitch::builder()
        .group("affine", &affine)
        .group("pass", &passthrough)
        .build();
    assert_eq!(sw.branch_names(), ["affine", "pass"]);

    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let x = g.add(FloatValue { value: 5.0 });
    let sel = g.add(Time); // tick 1, 2, 3…
    let cmp = g.add(Compare {
        op: "greater".into(),
        epsilon: 1e-9,
    });
    let thr = g.add(FloatValue { value: 1.5 });
    let n = g.add(sw);
    g.connect(x, "value", n, "x").unwrap();
    // select = (tick > 1.5): false on tick 1 (→ branch 0), true after (→ branch 1)
    g.connect(sel, "value", cmp, "a").unwrap();
    g.connect(thr, "value", cmp, "b").unwrap();
    g.connect(cmp, "value", n, "select").unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t1 = e.run_tick(&g);
    assert_eq!(
        t1.output(n, "y").unwrap().downcast_ref::<f64>(),
        Some(&20.0),
        "tick 1 → false → branch 0 (affine): 5·2+10"
    );
    let t2 = e.run_tick(&g);
    assert_eq!(
        t2.output(n, "y").unwrap().downcast_ref::<f64>(),
        Some(&5.0),
        "tick 2 → true → branch 1 (pass): 5+0"
    );
}

/// `defaults` entries travel with the body: a socketed `b` on the add node arrives both through
/// group inlining (as a real graph socket) and through `Loop`/`Map` bodies (as run overrides).
#[test]
fn body_spec_defaults_apply_in_instances_and_loops() {
    let spec: BodySpec = serde_json::from_value(serde_json::json!({
        "nodes": [ { "type": "octans.math.math", "config": { "op": "add" } } ],
        "edges": [],
        "inputs":  [ { "name": "x", "node": 0, "port": "a" } ],
        "outputs": [ { "name": "y", "node": 0, "port": "value" } ],
        "defaults": [ { "node": 0, "port": "b", "value": 10.0 } ],
    }))
    .unwrap();
    let tpl = GroupTemplate::from_spec("plus10", spec, factories(), &types()).unwrap();

    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let src = g.add(FloatValue { value: 5.0 });

    // inlined instance: the default becomes an editor-visible socket on the placed node
    let inst = g.add_group(&tpl).unwrap();
    let (ia, pa) = inst.input("x");
    g.connect(src, "value", ia, pa).unwrap();
    assert!(g.input_default(ia, "b").is_some(), "socket materialized");

    // loop body: 3 iterations of y = x + 10
    let lp = g.add(Loop::group(3, &tpl));
    g.connect(src, "value", lp, "x").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let t = engine.run_tick(&g);
    assert!(t.ok(), "{:?}", t.faults);
    let (on, op) = inst.output("y");
    assert_eq!(t.output(on, op).unwrap().downcast_ref::<f64>(), Some(&15.0));
    assert_eq!(
        t.output(lp, "y").unwrap().downcast_ref::<f64>(),
        Some(&35.0)
    );
}

#[test]
fn loop_count_is_a_wired_input_overriding_the_field() {
    // fib body (a,b)→(a+b,a); count field 3 gives s=5, but the `count` socket overrides it.
    let tpl = GroupTemplate::from_spec("fib", fib_spec(), factories(), &types()).unwrap();
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let one_a = g.add(FloatValue { value: 1.0 });
    let one_b = g.add(FloatValue { value: 1.0 });
    let lp = g.add(Loop::group(3, &tpl));
    // wire the two loop-through inputs (names a/b per fib_spec)
    g.connect(one_a, "value", lp, "a").unwrap();
    g.connect(one_b, "value", lp, "b").unwrap();
    // override the count socket to 4: (1,1)→(2,1)→(3,2)→(5,3)→(8,5) ⇒ s=8
    g.set_input_default(lp, "count", Value::new(4u32)).unwrap();

    let mut e = Mira::compile(&g).unwrap();
    let t = e.run_tick(&g);
    let s = *t.output(lp, "s").unwrap().downcast_ref::<f64>().unwrap();
    assert_eq!(s, 8.0, "wired count=4 overrides the field count=3");
}
