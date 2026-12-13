use serde_json::json;
use styio_config::compile;

fn conditional_rule(body: &str) -> String {
    format!("# run := (use_raw: bool, raw: string) => ?(use_raw) => {body}\n@export {{ run }}")
}

#[test]
fn recovery_in_a_conditional_keeps_the_outer_alternative() {
    let inner = r#"?| url(raw) | url("https://example.org/")"#;
    let outer = r#"url("https://else.test/")"#;
    let bytes = |body: &str| {
        compile("demo/entry", &conditional_rule(body))
            .unwrap()
            .canonical_bytes()
    };
    let direct = bytes(&format!("{inner} | {outer}"));
    assert_eq!(direct, bytes(&format!("({inner}) | {outer}")));
    assert_eq!(direct.len(), 522);
    let nested = format!(r#"?| url(raw) | ?(raw == "") => {outer} | url("https://example.org/")"#);
    assert_eq!(
        bytes(&format!("{nested} | {outer}")),
        bytes(&format!("({nested}) | {outer}"))
    );
    #[cfg(feature = "eval")]
    {
        let p = styio_config::runtime::prepare_bytes(&direct).unwrap();
        for (take, raw, host) in [
            (true, "https://ok.test/", "ok.test"),
            (true, "bad", "example.org"),
            (false, "bad", "else.test"),
            (false, "https://ok.test/", "else.test"),
        ] {
            let value = p
                .evaluate("run", &[json!(take), json!(raw)], Default::default())
                .unwrap();
            assert_eq!(value["host"], host);
        }
    }
}

#[test]
fn recovery_diagnostics_point_to_the_missing_branch_or_bad_name() {
    for (body, code, token) in [
        ("?| url(raw) | | url(raw)", "syntax", "| url(raw)"),
        ("?| url(raw) | url(raw)", "syntax", "@export"),
        ("?| url(raw) | url(raw) |", "syntax", "@export"),
        ("?| url(missing) | url(raw) | url(raw)", "name", "missing"),
        ("?| url(raw) | unknown | url(raw)", "name", "unknown"),
        ("?| url(raw) | url(raw) | absent", "name", "absent"),
    ] {
        let src = conditional_rule(body);
        let e = compile("demo/entry", &src).unwrap_err();
        assert_eq!(e.primaries().count(), 1, "{body}");
        assert_eq!(
            (e.code.as_str(), e.span.start),
            (code, src.rfind(token).unwrap()),
            "{body}"
        );
    }
    let src = format!(
        "{}\nv := run(raw:\"bad\", wrong:true)",
        conditional_rule("?| url(raw) | url(raw) | url(raw)")
    );
    let e = compile("demo/entry", &src).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.span.start),
        ("unknown-field", src.find("wrong").unwrap())
    );
}

#[test]
fn wide_arithmetic_and_ordering_stay_exact() {
    let m = compile(
        "sample/math",
        r#"
top: u128 := 340282366920938463463374607431768211455
prev := top - 1
higher := max(prev, top)
less := prev < top
low: i128 := -170141183460469231731687303715884105728
next := low + 1
lower := min(next, low)
@export { higher, less, lower, prev }
"#,
    )
    .unwrap();
    assert_eq!(m.values["sample/math.higher"].value, json!(u128::MAX));
    assert_eq!(m.values["sample/math.prev"].value, json!(u128::MAX - 1));
    assert_eq!(m.values["sample/math.less"].value, true);
    assert_eq!(m.values["sample/math.lower"].value, json!(i128::MIN));
}

#[test]
fn arithmetic_overflow_and_non_finite_results_fail() {
    for source in [
        "top: u128 := 340282366920938463463374607431768211455\nx := top + 1",
        "low: i128 := -170141183460469231731687303715884105728\nx := -low",
        "low: i128 := -170141183460469231731687303715884105728\nx := low / -1",
        "x: f64 := 1.0 / 0.0",
        "x: f32 := 0.0 / 0.0",
    ] {
        assert_eq!(
            compile("sample/math", &format!("{source}\n@export {{ x }}"))
                .unwrap_err()
                .code,
            "arithmetic",
            "{source}"
        );
    }
}

#[test]
fn canonical_float_and_lazy_operators() {
    let m = compile(
        "sample/math",
        r#"
n: f32 := 0.1
rounded: f32 := 16777216.0 + 1.0
zero: f64 := -0.0
small: f64 := 0.0000001
skip := false && (1 / 0 > 0)
text := $"v={rounded}; skip={skip}"
@export { n, rounded, zero, small, text }
"#,
    )
    .unwrap();
    assert_eq!(
        m.values["sample/math.n"].value.to_string(),
        "0.10000000149011612"
    );
    assert_eq!(m.values["sample/math.zero"].value.to_string(), "0");
    assert_eq!(m.values["sample/math.small"].value.to_string(), "1e-7");
    assert_eq!(m.values["sample/math.text"].value, "v=16777216; skip=false");
}

#[test]
fn spread_overrides_preserve_canonical_order() {
    let m = compile(
        "sample/data",
        r#"
__ : Row := (note?: string, n: i64)
base: Row := (n: 1)
row := (..base, note: "ok", n: 2)
items := [1, ..[2, 3], 4]
old := dict { "z": 1 }
table := dict { ..old, "z": 2, "a": 3 }
@export { Row, row, items, table }
"#,
    )
    .unwrap();
    assert_eq!(
        m.values["sample/data.row"].value.to_string(),
        r#"{"note":"ok","n":2}"#
    );
    assert_eq!(m.values["sample/data.items"].value, json!([1, 2, 3, 4]));
    assert_eq!(
        m.values["sample/data.table"].value.to_string(),
        r#"{"a":3,"z":2}"#
    );
}

const GUARDED: &str = r#"
__ : Row := { Item(n: i64 ?(n > 0)) }
# replace : Row := (x: i64) => ?| Item(n: x) | Item(n: 1)
"#;

#[test]
fn arithmetic_is_not_a_settlement_operation() {
    for attempt in ["12 / x", "(12 / x)", "((12 / x))", "x + 1"] {
        let src = format!("# run := (x: i64) => ?| {attempt} | 9\n@export {{ run }}");
        let e = compile("demo/entry", &src).unwrap_err();
        assert_eq!(e.primaries().count(), 1);
        assert_eq!(
            (e.code.as_str(), e.span.line, e.span.column),
            ("syntax", 1, 22)
        );
        assert_eq!(&src[e.span.start..e.span.end], "?|");
    }
}

#[test]
fn defaults_distinguish_forbidden_parameters_from_unknown_names() {
    for (name, code) in [("a", "field-scope"), ("z", "name")] {
        let src = format!("# run := (a:i64, b:i64 := {name}) => b\n@export {{ run }}");
        let e = compile("demo/entry", &src).unwrap_err();
        assert_eq!((e.code.as_str(), e.span.line, e.span.column), (code, 1, 27));
    }
}

#[test]
fn compilation_does_not_recover_guard_failure() {
    let source = format!("{GUARDED}\nr := replace(0)\n@export {{ Row, r }}");
    assert_eq!(compile("sample/guard", &source).unwrap_err().code, "guard");
}

#[cfg(feature = "eval")]
#[test]
fn recovery_only_handles_runtime_construction_and_guard_errors() {
    use styio_config::runtime::{Budget, prepare};
    let source = format!(
        r#"{GUARDED}
# divide := (x:i64, raw:string) => ?| url(?(12 / x > 0) => raw | "relative") | url("https://example.org/")
# delay := (x: string) => ?| duration(x) | duration("1s")
@export {{ Row, replace, divide, delay }}
"#
    );
    let m = prepare(compile("sample/guard", &source).unwrap()).unwrap();
    let run = |name: &str, arg| m.evaluate(name, &[arg], Budget::default());
    assert_eq!(
        run("replace", json!(0)).unwrap(),
        json!({"sample/guard.Row.Item":{"n":1}})
    );
    assert_eq!(
        run("replace", json!(2)).unwrap(),
        json!({"sample/guard.Row.Item":{"n":2}})
    );
    let divide = |x, raw| m.evaluate("divide", &[json!(x), json!(raw)], Budget::default());
    assert_eq!(divide(0, "bad").unwrap_err().code, "arithmetic");
    assert_eq!(divide(1, "bad").unwrap()["host"], "example.org");
    assert_eq!(divide(1, "https://ok.test/").unwrap()["host"], "ok.test");
    assert_eq!(
        divide(-1, "https://ok.test/").unwrap()["host"],
        "example.org"
    );
    assert_eq!(
        run("delay", json!("bad")).unwrap(),
        json!({"seconds":1,"nanos":0})
    );
}

#[cfg(feature = "eval")]
#[test]
fn each_binds_nested_patterns_and_invokes_named_references() {
    use styio_config::runtime::{Budget, prepare};
    let mut module = compile(
        "sample/map",
        r#"
# inc := (x: i64) => x + 1
# apply := (pairs: list[(string, list[i64])]) => [0]
@export { inc, apply }
"#,
    )
    .unwrap();
    module.callables.get_mut("sample/map.apply").unwrap()[0].body=serde_json::from_value(json!({
        "each":{
            "over":{"param":"pairs"},
            "bind":{"tuple":[{"any":{}},{"list":[{"bind":"x"}]}]},
            "body":{"call_value":{
                "fn":{"lit":{"type":{"fn":{"params":["i64"],"result":"i64"}},"value":{"styio/ir.FnRef":{"name":"sample/map.inc"}}}},
                "args":[{"local":"x"}]
            }}
        }
    })).unwrap();
    let m = prepare(module).unwrap();
    let args = [json!([["a", [2]], ["b", [4]]])];
    assert_eq!(
        m.evaluate("apply", &args, Budget::default()).unwrap(),
        json!([3, 5])
    );
    let shallow = Budget {
        depth: 1,
        ..Budget::default()
    };
    assert_eq!(
        m.evaluate("apply", &args, shallow).unwrap_err().code,
        "depth"
    );
}
