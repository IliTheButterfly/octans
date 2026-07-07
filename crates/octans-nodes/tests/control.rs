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

struct FConst {
    v: f64,
}
#[node(id = "test.fconst", out = "out")]
impl FConst {
    fn process(&self) -> f64 {
        self.v
    }
}

/// A feedback portal INSIDE a loop body (was forbidden). The body computes out = acc + prev, where
/// `prev` is the z⁻¹ portal (last iteration's out): seeded acc=1, prev=0 → out doubles each
/// iteration → 2^(count-1). And because a loop RESETS its interior portals each tick, running the
/// same tick twice yields the same result (the delay line doesn't leak across ticks).
/// A Simulation Zone persists state ACROSS ticks (unlike a Loop, which re-seeds each tick): a
/// counter body `s' = s + 1` seeded at 0 yields 1, 2, 3 on successive ticks. `reset` re-seeds.
#[test]
fn sim_zone_persists_state_across_ticks_and_resets_on_demand() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);

    let body = group("counter", |gg| {
        let one = gg.add(FConst { v: 1.0 });
        let add = gg.add(AddF); // out = a + b
        gg.input("s", add, "a");
        gg.connect(one, "out", add, "b");
        gg.output("s", add, "out");
    });
    let seed = g.add(FConst { v: 0.0 });
    let sim = g.add(SimZone::group(&body));
    g.connect(seed, "out", sim, "s").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let step = |e: &mut Mira, g: &Graph| {
        *e.run_tick(g)
            .output(sim, "s")
            .unwrap()
            .downcast_ref::<f64>()
            .unwrap()
    };
    assert_eq!(step(&mut engine, &g), 1.0, "tick 1: 0 + 1");
    assert_eq!(
        step(&mut engine, &g),
        2.0,
        "tick 2: state persisted (1 + 1)"
    );
    assert_eq!(
        step(&mut engine, &g),
        3.0,
        "tick 3: 2 + 1 — persistent, not re-seeded"
    );

    // asserting `reset` re-seeds: drive it true and the count restarts from the seed
    g.set_input_default(sim, "reset", Value::new(true)).unwrap();
    let mut e2 = Mira::compile(&g).unwrap();
    assert_eq!(
        step(&mut e2, &g),
        1.0,
        "reset re-seeds to 0 each tick → always 1"
    );
    assert_eq!(step(&mut e2, &g), 1.0, "still 1 while reset stays true");
}

#[test]
fn portal_inside_a_loop_body_feeds_back_per_iteration_and_resets_each_tick() {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);

    let body = group("powloop", |gg| {
        let p = gg.add_portal(TypeSpec::scalar("octans.f64"), Value::new(0.0f64));
        let reader = gg.add_boxed(Box::new(p.reader("prev")));
        let add = gg.add(AddF); // out = a + b
        let writer = gg.add_boxed(Box::new(p.writer("inp")));
        gg.input("acc", add, "a"); // loop-through accumulator
        gg.connect(reader, "prev", add, "b"); // b = last iteration's out (z⁻¹)
        gg.connect(add, "out", writer, "inp"); // store this iteration's out into the portal
        gg.output("acc", add, "out");
    });
    let seed = g.add(FConst { v: 1.0 });
    let lp = g.add(Loop::group(5, &body));
    g.connect(seed, "out", lp, "acc").unwrap();

    let mut engine = Mira::compile(&g).unwrap();
    let out1 = *engine
        .run_tick(&g)
        .output(lp, "acc")
        .unwrap()
        .downcast_ref::<f64>()
        .unwrap();
    assert_eq!(
        out1, 16.0,
        "acc doubles per iteration via the z⁻¹ portal: 2^(5-1)"
    );
    // second tick: identical, because the loop reset its interior portal to the seed
    let out2 = *engine
        .run_tick(&g)
        .output(lp, "acc")
        .unwrap()
        .downcast_ref::<f64>()
        .unwrap();
    assert_eq!(
        out2, 16.0,
        "interior portal reset each tick — no cross-tick leak"
    );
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
