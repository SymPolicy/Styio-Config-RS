use serde_json::json;
use styio_config::compile;
#[cfg(feature = "eval")]
use styio_config::runtime::{Budget, prepare, prepare_bytes};

const PREFIX: &str = r#"
__ : Row := (a:i64,b:duration)
__ : Tag := { Pair(a:i64,b:duration) }
# pair(a:i64,b:duration) => a
# base(x:string) => duration(x)
"#;

#[test]
fn order_in_constants_and_rules() {
    for (result, form) in [
        ("i64", "pair({args})"),
        ("Row", "({args})"),
        ("Tag", "Pair({args})"),
        ("Row", "(..row, {args})"),
    ] {
        for (args, code, token) in [
            ("b: base(x), a: 1 / n", "construction", "(x)\n"),
            ("a: 1 / n, b: base(x)", "arithmetic", "/ n"),
        ] {
            let body = form.replace("{args}", args);
            let src = format!(
                "{PREFIX}row: Row := (a:1,b:duration(\"1s\"))\n# run: {result} := (x:string,n:i64) => {body}\n"
            );
            let bad = format!("{src}answer := run(\"bad\",0)\n@export {{answer,Row,Tag}}");
            let err = compile("p/m", &bad).unwrap_err();
            assert_eq!(err.code, code, "{body}");
            assert_eq!(err.span.start, src.find(token).unwrap(), "{body}");
            #[cfg(feature = "eval")]
            {
                let m = compile("p/m", &format!("{src}@export {{run,Row,Tag}}")).unwrap();
                let bytes = m.canonical_bytes();
                let rule = prepare(m).unwrap();
                let args = [json!("bad"), json!(0)];
                let e = rule.evaluate("run", &args, Budget::default()).unwrap_err();
                assert_eq!((e.code, e.span), (code.into(), err.span), "{body}");
                let external = prepare_bytes(&bytes).unwrap();
                assert_eq!(
                    external
                        .evaluate("run", &args, Budget::default())
                        .unwrap_err()
                        .code,
                    code
                );
                let ok = external
                    .evaluate("run", &[json!("2m"), json!(1)], Budget::default())
                    .unwrap();
                let row = json!({"a":1,"b":{"seconds":120,"nanos":0}});
                assert_eq!(
                    ok,
                    match result {
                        "Row" => row,
                        "Tag" => json!({"p/m.Tag.Pair":row}),
                        _ => json!(1),
                    }
                );
            }
        }
    }
}

#[test]
fn selection_skips_failed_computations() {
    for (expr, want) in [
        ("?(true) => 7 | 1 / n", json!(7)),
        ("?(false) => 1 / n | 7", json!(7)),
        ("n ?= { 1 => 1/n 0 ?(false) => 1/n _ => 7 }", json!(7)),
        ("false && (1 / n == 0)", json!(false)),
        ("true || (1 / n == 0)", json!(true)),
        (
            "?| duration(raw) | duration($\"{1/n}s\")",
            json!({"seconds":1,"nanos":0}),
        ),
        ("?(true) => 7 | timestamp(raw).seconds", json!(7)),
        ("?(false) => timestamp(raw).seconds | 7", json!(7)),
    ] {
        let src =
            format!("# run(n:i64,raw:string) => {expr}\na := run(0,\"1s\")\n@export {{a,run}}");
        let m = compile("p/m", &src).unwrap_or_else(|e| panic!("{expr}: {e}"));
        assert_eq!(m.values["p/m.a"].value, want);
        #[cfg(feature = "eval")]
        assert_eq!(
            prepare_bytes(&m.canonical_bytes())
                .unwrap()
                .evaluate("run", &[json!(0), json!("1s")], Budget::default())
                .unwrap(),
            want
        );
    }
    // Invalid constants are static diagnostics even on unselected paths.
    let err = compile(
        "p/m",
        r#"a := ?(true) => 7 | timestamp("bad").seconds @export {a}"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "construction");
}

#[test]
fn direction_time_consistency_and_precision() {
    let common = r#"
__ : R := (v:i64, twice:#(i64):i64)
# twice(n:i64) => n*2
r:R := (v:3,twice:twice)
"#;
    for (left, right, expected) in [
        (
            "# run(n:i64) => (n+1)*2",
            "# run: i64 := (n:i64) => { tmp := n+1\n <| tmp*2 }",
            json!(8),
        ),
        (
            "# run(n:i64) => r.twice(r.v)",
            "# run(n:i64) => r\n.twice(r\n.v)",
            json!(6),
        ),
        (
            "# run(n:i64) => [n,n+1] >> #(x) => { <| x+x }",
            "# run(n:i64) => [n,n+1]\n >> #(x) => { <| x+x }",
            json!([6, 8]),
        ),
        (
            "# run(n:i64) => twice(n)",
            "# run(n:i64) => twice(n:n)",
            json!(6),
        ),
        (
            "# run(n:i64) => twice(n+1)",
            "# run(n:i64) => { tmp := n+1\n <| twice(tmp) }",
            json!(8),
        ),
        ("# run(n:i64) => n+1*2", "# run(n:i64) => n+(1*2)", json!(5)),
    ] {
        let make = |body: &str, annotation: &str| {
            compile("p/m",&format!("{common}{body}\nseed{annotation} := 3\nanswer := run(seed)\n@export {{run,answer,seed}}")).unwrap_or_else(|e|panic!("{body}: {e}"))
        };
        let a = make(left, "");
        let b = make(right, ": i64");
        assert_eq!(a.canonical_bytes(), b.canonical_bytes(), "{right}");
        assert_eq!(a.values["p/m.answer"].value, expected);
        #[cfg(feature = "eval")]
        assert_eq!(
            prepare_bytes(&b.canonical_bytes())
                .unwrap()
                .evaluate("run", &[json!(3)], Budget::default())
                .unwrap(),
            expected
        );
    }
}

#[test]
fn local_reasoning_has_no_ambient_coercions() {
    let m = compile(
        "p/m",
        r#"
        __ : R := (n:i64,note?:string)
        r:R := (n:1)
        note := r.note | "missing"
        room := @env("DEMO_ROOM")
        marker := @secret("placeholder")
        # parse(raw:string) => ?| duration(raw) | duration("2s")
        @export {note,room,marker,parse}
    "#,
    )
    .unwrap();
    assert_eq!(m.values["p/m.note"].value, "missing");
    assert_eq!(
        m.values["p/m.room"].value,
        json!({"styio/resource.Env":{"name":"DEMO_ROOM"}})
    );
    assert_eq!(
        m.values["p/m.marker"].value,
        json!({"styio/resource.Secret":{"name":"placeholder"}})
    );
    #[cfg(feature = "eval")]
    {
        let rule = prepare_bytes(&m.canonical_bytes()).unwrap();
        for (raw, seconds) in [("bad", 2), ("3s", 3)] {
            assert_eq!(
                rule.evaluate("parse", &[json!(raw)], Budget::default())
                    .unwrap(),
                json!({"seconds":seconds,"nanos":0})
            );
        }
    }
    for src in [
        "__ : R := (note?:string) # f(x:R) => x.note @export { f }",
        "a: url := \"https://example.org\" @export { a }",
        "a:u8 := 256 @export {a}",
        "a: i64 := 2.5 @export { a }",
        "a := @secret(\"placeholder\") == @secret(\"placeholder\") @export { a }",
        "a := @env(\"DEMO_ROOM\").value @export { a }",
        "a := [1,2]\n>>\n#(n) => { <| n } @export { a }",
        "a := 3 >> #(n) => { <| n } @export {a}",
        "a := #(n:i64) => n >> [1,2] @export {a}",
    ] {
        let err = compile("p/m", src).unwrap_err();
        assert!(err.span.start < src.len(), "{src}");
    }
}
