use styio_config::compile;

const PACK: &str = "# pack := (a: i64, b: i64) => a * 10 + b";

#[test]
fn grouped_assignments_are_not_expressions() {
    for body in ["v := f(q.a = 2)", "v := (q.a = 2)", "v := [q.a = 2]"] {
        let src = format!("# f(x:i64) => x\n{body}\n@export {{ v }}");
        let error = compile("demo/entry", &src).unwrap_err();
        assert_eq!(error.primaries().count(), 1);
        let offset = src.rfind('=').unwrap();
        assert_eq!(
            (error.code.as_str(), error.span.start, error.span.end),
            ("syntax", offset, offset + 1)
        );
        if body.starts_with("v := f") {
            assert_eq!((error.span.line, error.span.column), (2, 12));
        }
    }
}

#[test]
fn constant_arithmetic_preserves_call_order_and_runtime_range_checks() {
    for (first, second) in [("b = y + 1", "a = 12 / x"), ("a = 12 / x", "b = y + 1")] {
        let rule =
            format!("{PACK}\n# run(x:i64,y:i64) => pack({first}, {second})\n@export {{ run }}");
        #[cfg(feature = "eval")]
        let prepared =
            styio_config::runtime::prepare(compile("demo/entry", &rule).unwrap()).unwrap();
        for (x, y, op) in [
            (0, i64::MAX, if first.starts_with('b') { '+' } else { '/' }),
            (3, i64::MAX, '+'),
            (0, 6, '/'),
        ] {
            let src = format!("{rule}\nresult := run({x},{y})");
            let e = compile("demo/entry", &src).unwrap_err();
            let offset = rule.rfind(op).unwrap();
            assert_eq!(
                (e.code.as_str(), e.span.start, e.span.end),
                ("arithmetic", offset, offset + 1),
                "{src}"
            );
            #[cfg(feature = "eval")]
            {
                let dynamic = prepared
                    .evaluate("run", &[x.into(), y.into()], Default::default())
                    .unwrap_err();
                assert_eq!(
                    dynamic.code,
                    if op == '+' {
                        "integer-range"
                    } else {
                        "arithmetic"
                    }
                );
                assert_eq!(dynamic.span, e.span);
            }
        }
    }
    for expr in ["9223372036854775808", "[0..9223372036854775808]"] {
        let src = format!("x := {expr}\n@export {{ x }}");
        assert_eq!(
            compile("demo/entry", &src).unwrap_err().code,
            "integer-range"
        );
    }
}

#[test]
fn named_values_read_the_caller_without_rebinding_it() {
    let src = format!(
        "{PACK}\nb := 9\nresult := pack(b = 2, a = b)\nsame := b == 9\n@export {{ result, b, same }}"
    );
    let m = compile("demo/entry", &src).unwrap();
    assert_eq!(m.values["demo/entry.result"].value, 92);
    assert_eq!(m.values["demo/entry.b"].value, 9);
    assert_eq!(m.values["demo/entry.same"].value, true);
}

#[test]
fn unrelated_equals_keep_their_lexical_locations() {
    for body in [
        "b = 9\nc = 8\n@export {}",
        "x := (b = 3)\n@export {}",
        "x := 1\n@export { x = 2 }",
        "__ : Row := (n: i64)\nx: Row := (n = 3)\n@export {}",
        "__ : S := { Data(n: i64), Idle }\nx: S := Data(n = 3)\n@export {}",
        "# f(n: i64 = 2) => n\n@export {}",
    ] {
        let err = compile("demo/entry", body).unwrap_err();
        let expected: Vec<_> = body.match_indices(" = ").map(|(i, _)| i + 1).collect();
        let actual: Vec<_> = err
            .primaries()
            .map(|e| {
                assert_eq!(e.code, "lex", "{body}");
                assert_eq!(e.span.end, e.span.start + 1);
                e.span.start
            })
            .collect();
        assert_eq!(actual, expected, "{body}");
    }
}

#[test]
fn equals_is_not_assignment_or_a_payload_separator() {
    for body in [
        "x := pack(b = 2, a = b)",
        "x := pack(b = 2, b = 3)",
        "x := pack(b = 2, other = 3)",
        "x := pack(b = 2, 3)",
        "x := pack(b = 2, a = b = 9)",
    ] {
        assert!(
            compile("demo/entry", &format!("{PACK}\n{body}\n@export {{}}")).is_err(),
            "{body}"
        );
    }
}

#[test]
fn argument_failures_follow_source_order_not_parameter_order() {
    for (args, code) in [
        ("b = duration(s), a = 1 / n", "construction"),
        ("a = 1 / n, b = duration(s)", "arithmetic"),
    ] {
        let src = format!(
            "# take(a:i64,b:duration) => a\n# run(s:string,n:i64) => take({args})\n@export {{ run }}"
        );
        let bad = format!("{src}\nx := run(\"bad\",0)");
        assert_eq!(compile("demo/entry", &bad).unwrap_err().code, code);
        #[cfg(feature = "eval")]
        {
            use serde_json::json;
            let bytes = compile("demo/entry", &src).unwrap().canonical_bytes();
            let rule = styio_config::runtime::prepare_bytes(&bytes).unwrap();
            let e = rule
                .evaluate("run", &[json!("bad"), json!(0)], Default::default())
                .unwrap_err();
            assert_eq!(e.code, code);
        }
    }
}
