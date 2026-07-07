//! Broad correctness coverage for the Math / Vector-Math / logic node operations — every op
//! evaluated through a real engine tick.

use octans_core::*;
use octans_nodes::*;

/// Run a scalar Math op over (a, b, c). Ports absent for the op's arity are simply not connected.
fn math(op: &str, a: f64, b: f64, c: f64) -> f64 {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let m = g.add(Math { op: op.into() });
    let va = g.add(FloatValue { value: a });
    let vb = g.add(FloatValue { value: b });
    let vc = g.add(FloatValue { value: c });
    let _ = g.connect(va, "value", m, "a");
    let _ = g.connect(vb, "value", m, "b");
    let _ = g.connect(vc, "value", m, "c");
    let mut e = Mira::compile(&g).unwrap();
    *e.run_tick(&g)
        .output(m, "value")
        .unwrap()
        .downcast_ref::<f64>()
        .unwrap()
}

#[test]
fn math_arithmetic_and_guards() {
    assert_eq!(math("add", 2.0, 3.0, 0.0), 5.0);
    assert_eq!(math("subtract", 5.0, 3.0, 0.0), 2.0);
    assert_eq!(math("multiply", 4.0, 3.0, 0.0), 12.0);
    assert_eq!(math("divide", 6.0, 3.0, 0.0), 2.0);
    assert_eq!(
        math("divide", 1.0, 0.0, 0.0),
        0.0,
        "divide-by-zero is guarded"
    );
    assert_eq!(math("modulo", 7.0, 3.0, 0.0), 1.0);
    assert_eq!(math("modulo", 7.0, 0.0, 0.0), 0.0, "mod-by-zero is guarded");
    assert_eq!(math("power", 2.0, 10.0, 0.0), 1024.0);
    assert_eq!(math("multiply_add", 2.0, 3.0, 4.0), 10.0);
    assert_eq!(math("sqrt", 9.0, 0.0, 0.0), 3.0);
    assert_eq!(math("sqrt", -1.0, 0.0, 0.0), 0.0, "sqrt clamps negatives");
    assert_eq!(math("abs", -4.0, 0.0, 0.0), 4.0);
}

#[test]
fn math_comparison_and_rounding() {
    assert_eq!(math("min", 2.0, 7.0, 0.0), 2.0);
    assert_eq!(math("max", 2.0, 7.0, 0.0), 7.0);
    assert_eq!(math("less_than", 1.0, 2.0, 0.0), 1.0);
    assert_eq!(math("less_than", 3.0, 2.0, 0.0), 0.0);
    assert_eq!(math("greater_than", 3.0, 2.0, 0.0), 1.0);
    assert_eq!(math("sign", -3.0, 0.0, 0.0), -1.0);
    assert_eq!(math("sign", 3.0, 0.0, 0.0), 1.0);
    assert_eq!(math("sign", 0.0, 0.0, 0.0), 0.0);
    assert_eq!(math("compare", 1.0, 1.05, 0.1), 1.0, "|a-b|<=c");
    assert_eq!(math("compare", 1.0, 1.5, 0.1), 0.0);
    assert_eq!(math("floor", 2.7, 0.0, 0.0), 2.0);
    assert_eq!(math("ceil", 2.1, 0.0, 0.0), 3.0);
    assert_eq!(math("round", 2.5, 0.0, 0.0), 3.0);
    assert_eq!(math("trunc", 2.9, 0.0, 0.0), 2.0);
    assert_eq!(math("fract", 2.25, 0.0, 0.0), 0.25);
}

#[test]
fn math_trig_and_conversion() {
    let close = |x: f64, y: f64| (x - y).abs() < 1e-9;
    assert!(close(
        math("sin", std::f64::consts::FRAC_PI_2, 0.0, 0.0),
        1.0
    ));
    assert!(close(math("cos", 0.0, 0.0, 0.0), 1.0));
    assert!(close(math("tan", 0.0, 0.0, 0.0), 0.0));
    assert!(close(
        math("atan2", 1.0, 1.0, 0.0),
        std::f64::consts::FRAC_PI_4
    ));
    assert!(close(
        math("radians", 180.0, 0.0, 0.0),
        std::f64::consts::PI
    ));
    assert!(close(
        math("degrees", std::f64::consts::PI, 0.0, 0.0),
        180.0
    ));
    assert!(close(
        math("asin", 1.0, 0.0, 0.0),
        std::f64::consts::FRAC_PI_2
    ));
}

#[test]
fn math_unknown_op_is_zero() {
    assert_eq!(math("bogus", 1.0, 2.0, 3.0), 0.0);
}

/// Vector Math over a, b, s (unused ports simply unconnected → defaults).
fn vmath(op: &str, a: [f64; 3], b: [f64; 3], s: f64) -> [f64; 3] {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    register_tracking_types(&mut reg);
    let mut g = Graph::new(reg);
    let m = g.add(VectorMath { op: op.into() });
    let va = g.add(CombineXYZ);
    let vb = g.add(CombineXYZ);
    for (n, v) in [(va, a), (vb, b)] {
        let (x, y, z) = (
            g.add(FloatValue { value: v[0] }),
            g.add(FloatValue { value: v[1] }),
            g.add(FloatValue { value: v[2] }),
        );
        g.connect(x, "value", n, "x").unwrap();
        g.connect(y, "value", n, "y").unwrap();
        g.connect(z, "value", n, "z").unwrap();
    }
    let vs = g.add(FloatValue { value: s });
    let _ = g.connect(va, "vector", m, "a");
    let _ = g.connect(vb, "vector", m, "b");
    let _ = g.connect(vs, "value", m, "s");
    let mut e = Mira::compile(&g).unwrap();
    e.run_tick(&g)
        .output(m, "vector")
        .unwrap()
        .downcast_ref::<Pt3>()
        .unwrap()
        .0
}

#[test]
fn vector_math_full_op_set() {
    assert_eq!(
        vmath("add", [1.0, 2.0, 3.0], [4.0, 5.0, 6.0], 0.0),
        [5.0, 7.0, 9.0]
    );
    assert_eq!(
        vmath("subtract", [4.0, 5.0, 6.0], [1.0, 2.0, 3.0], 0.0),
        [3.0, 3.0, 3.0]
    );
    assert_eq!(
        vmath("multiply", [1.0, 2.0, 3.0], [2.0, 2.0, 2.0], 0.0),
        [2.0, 4.0, 6.0]
    );
    assert_eq!(
        vmath("divide", [4.0, 6.0, 8.0], [2.0, 2.0, 2.0], 0.0),
        [2.0, 3.0, 4.0]
    );
    assert_eq!(
        vmath("min", [1.0, 5.0, 3.0], [4.0, 2.0, 6.0], 0.0),
        [1.0, 2.0, 3.0]
    );
    assert_eq!(
        vmath("max", [1.0, 5.0, 3.0], [4.0, 2.0, 6.0], 0.0),
        [4.0, 5.0, 6.0]
    );
    assert_eq!(
        vmath("negate", [1.0, -2.0, 3.0], [0.0; 3], 0.0),
        [-1.0, 2.0, -3.0]
    );
    assert_eq!(
        vmath("abs", [-1.0, 2.0, -3.0], [0.0; 3], 0.0),
        [1.0, 2.0, 3.0]
    );
    assert_eq!(
        vmath("scale", [1.0, 2.0, 3.0], [0.0; 3], 3.0),
        [3.0, 6.0, 9.0]
    );
    assert_eq!(
        vmath("cross", [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], 0.0),
        [0.0, 0.0, 1.0]
    );
    assert_eq!(
        vmath("normalize", [3.0, 0.0, 4.0], [0.0; 3], 0.0),
        [0.6, 0.0, 0.8]
    );
    assert_eq!(
        vmath("lerp", [0.0; 3], [10.0, 20.0, 30.0], 0.5),
        [5.0, 10.0, 15.0]
    );
}

/// Boolean logic node.
fn boolean(op: &str, a: bool, b: bool) -> bool {
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let m = g.add(BoolMath { op: op.into() });
    let va = g.add(BoolValue { value: a });
    let vb = g.add(BoolValue { value: b });
    let _ = g.connect(va, "value", m, "a");
    let _ = g.connect(vb, "value", m, "b");
    let mut e = Mira::compile(&g).unwrap();
    *e.run_tick(&g)
        .output(m, "value")
        .unwrap()
        .downcast_ref::<bool>()
        .unwrap()
}

#[test]
fn portal_zn_delays_by_n_ticks() {
    // A z⁻² feedback: the reader yields the value the writer captured 2 ticks ago.
    let mut reg = Registry::new();
    register_primitives(&mut reg);
    let mut g = Graph::new(reg);
    let (reader, writer) = g.add_feedback_n(TypeSpec::scalar("octans.f64"), Value::new(100.0), 2);
    let time = g.add(Time); // emits the (monotonic) tick as f64
    g.connect(time, "value", writer, "value").unwrap();
    let mut e = Mira::compile(&g).unwrap();
    let read = |e: &mut Mira, g: &Graph| {
        *e.run_tick(g)
            .output(reader, "value")
            .unwrap()
            .downcast_ref::<f64>()
            .unwrap()
    };
    let v: Vec<f64> = (0..4).map(|_| read(&mut e, &g)).collect();
    assert_eq!(
        v[0], 100.0,
        "tick 0 reads the initial (nothing written 2 ago)"
    );
    assert_eq!(v[1], 100.0, "tick 1 still the initial");
    assert!(
        v[2] < v[3],
        "from tick 2 on, the reader yields the delayed (advancing) Time values: {v:?}"
    );
}

#[test]
fn boolean_logic_ops() {
    assert!(boolean("and", true, true));
    assert!(!boolean("and", true, false));
    assert!(boolean("or", false, true));
    assert!(!boolean("or", false, false));
    assert!(boolean("xor", true, false));
    assert!(!boolean("xor", true, true));
    assert!(boolean("not", false, false));
    assert!(!boolean("not", true, false));
}
