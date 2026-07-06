//! Switch routes one of N inputs; Loop applies a body a fixed number of times.

use octans_core::*;
use octans_macros::node;

struct Const {
    v: u32,
}
#[node(id = "test.const", out = "out")]
impl Const {
    fn process(&self) -> u32 {
        self.v
    }
}

struct AddOne;
#[node(id = "test.add_one", out = "out")]
impl AddOne {
    fn process(&self, x: &u32) -> u32 {
        *x + 1
    }
}

#[test]
fn switch_routes_the_selected_input() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);

    let a = g.add(Const { v: 10 });
    let b = g.add(Const { v: 20 });
    let c = g.add(Const { v: 30 });
    let sel = g.add(Const { v: 1 });
    let sw = g.add(Switch::new::<u32>(3));
    g.connect(sel, "out", sw, "select").unwrap();
    g.connect(a, "out", sw, "in0").unwrap();
    g.connect(b, "out", sw, "in1").unwrap();
    g.connect(c, "out", sw, "in2").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let out = *engine
        .run_tick(&g)
        .output(sw, "out")
        .unwrap()
        .downcast_ref::<u32>()
        .unwrap();
    assert_eq!(out, 20, "select = 1 forwards in1");
}

struct AddF;
#[node(id = "test.add_f", out = "out")]
impl AddF {
    fn process(&self, a: &f64, b: &f64) -> f64 {
        *a + *b
    }
}

/// A loop body input named `index` is the implicit iteration counter (no separate LoopIndex node):
/// acc' = acc + index over 4 iterations from 0 → 0+1+2+3 = 6. Also proves the `index` input is
/// NOT exposed on the Loop node (it's injected), only the loop-through `acc`.
#[test]
fn loop_index_boundary_injects_the_iteration() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);

    let body = group("accbody", |gg| {
        let add = gg.add(AddF);
        gg.input("acc", add, "a"); // loop-through accumulator
        gg.input("index", add, "b"); // implicit iteration counter
        gg.output("acc", add, "out");
    });
    let seed = g.add(Const { v: 0 });
    let to_f = g.add(U32ToF); // 0u32 → 0.0f64 so it can feed the f64 `acc`
    let lp = g.add(Loop::group(4, &body));
    // the Loop exposes `count` + `acc`, but NOT `index` (it's injected internally)
    let names: Vec<&str> = lp_inputs(&g, lp);
    assert!(
        names.contains(&"acc"),
        "loop-through acc is wired from outside"
    );
    assert!(
        !names.contains(&"index"),
        "the index input is injected, not exposed"
    );
    g.connect(seed, "out", to_f, "x").unwrap();
    g.connect(to_f, "out", lp, "acc").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let out = *engine
        .run_tick(&g)
        .output(lp, "acc")
        .unwrap()
        .downcast_ref::<f64>()
        .unwrap();
    assert_eq!(out, 6.0, "acc += iteration over 0..4 = 0+1+2+3");
}

fn lp_inputs(g: &Graph, id: NodeId) -> Vec<&'static str> {
    g.node(id)
        .unwrap()
        .inputs()
        .into_iter()
        .map(|p| p.name)
        .collect()
}

struct U32ToF;
#[node(id = "test.u32_to_f", out = "out")]
impl U32ToF {
    fn process(&self, x: &u32) -> f64 {
        *x as f64
    }
}

#[test]
fn loop_applies_body_count_times() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);

    let c = g.add(Const { v: 0 });
    let lp = g.add(Loop::new(5, AddOne)); // +1, five times
    g.connect(c, "out", lp, "x").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let out = *engine
        .run_tick(&g)
        .output(lp, "out")
        .unwrap()
        .downcast_ref::<u32>()
        .unwrap();
    assert_eq!(out, 5, "0 looped through +1 five times");
}
