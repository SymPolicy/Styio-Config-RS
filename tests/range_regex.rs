use serde_json::json;
use styio_config::compile;

#[test]
fn inclusive_ranges_in_data_and_static_helpers() {
    let src = r#"
        # seq(lo:i64,hi:i64) => [lo..hi]
        # choose(yes:bool) => ?(yes) => [1..3] | [1..9223372036854775807]
        # fixed(n:i64) => [1..2+1]
        xs := seq(1,3)
        ys := [1..3] >> #(n) => { <| n*2 }
        zs := [..seq(-2,0), ..[1..2]]
        same := choose(true)
        empty := [5..3]
        hi := [9223372036854775806..9223372036854775807]
        lo := [-9223372036854775808..-9223372036854775808]
        @export {xs,ys,zs,same,empty,hi,lo,fixed}
    "#;
    let m = compile("p/m", src).unwrap();
    for (name, want) in [
        ("xs", json!([1, 2, 3])),
        ("ys", json!([2, 4, 6])),
        ("zs", json!([-2, -1, 0, 1, 2])),
        ("same", json!([1, 2, 3])),
        ("empty", json!([])),
        ("hi", json!([i64::MAX - 1, i64::MAX])),
        ("lo", json!([i64::MIN])),
    ] {
        assert_eq!(m.values[&format!("p/m.{name}")].value, want);
    }
    assert_eq!(m.callables.len(), 1);
    let bytes = m.canonical_bytes();
    let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        doc["callables"]["p/m.fixed"][0]["body"],
        json!({"lit":{"type":{"list":"i64"},"value":[1,2,3]}})
    );
    #[cfg(feature = "eval")]
    assert_eq!(
        styio_config::runtime::prepare_bytes(&bytes)
            .unwrap()
            .evaluate("fixed", &[json!(0)], Default::default())
            .unwrap(),
        json!([1, 2, 3])
    );
}

#[test]
fn range_rejects_invalid_bounds_and_unrepresentable_exports() {
    for (expr, code) in [
        ("[1..3..1]", "syntax"),
        ("[1..3,4]", "syntax"),
        ("[true..1]", "type"),
        ("[0..9223372036854775808]", "integer-range"),
        ("[-9223372036854775808..9223372036854775807]", "budget"),
        ("[0..10000000]", "budget"),
        ("[1000000000000000000..1000000000001000000]", "size"),
    ] {
        let e = compile("p/m", &format!("v := {expr}\n@export {{v}}")).unwrap_err();
        assert_eq!(e.code, code, "{expr}: {e}");
    }
    let src = "# seq(n:i64) => [0..n]\n# run(n:i64) => seq(n)\n@export {run}";
    let e = compile("p/m", src).unwrap_err();
    assert_eq!(e.code, "ir-range");
    assert_eq!(e.span.start, src.find('[').unwrap());
    assert!(e.message.contains("IR v1"));
    let src = "v := [1/0..2/0]\n@export {v}";
    assert_eq!(
        compile("p/m", src).unwrap_err().span.start,
        src.find('/').unwrap()
    );
    #[cfg(feature = "eval")]
    {
        let bytes=br#"{"styio_ir":1,"edition":"2026","module":"p/m","types":{},"values":{},"callables":{"p/m.run":[{"params":[],"result":{"list":"i64"},"body":{"pending_range":[]}}]}}"#;
        assert!(styio_config::runtime::prepare_bytes(bytes).is_err());
    }
}

#[test]
fn re2_syntax_preserves_original_pattern() {
    let cases = [
        (r"\Q.\E", true),
        (r"\Q[.*\u0041", true),
        (r"foo\Q(\E[0-9]", true),
        (r"\u0041", false),
        (r"\U00000041", false),
        (r"\u{41}", false),
        (r"\x41", true),
        (r"\x{41}", true),
        (r"\x4", false),
        (r"\x{110000}", false),
        (r"\\u0041", true),
        (r"\\\u0041", false),
        (r"[\u0041]", false),
        (r"[\Q.\E]", false),
        (r"[\\u0041]", true),
        (r"[\x41-\x{5a}]", true),
        (r"\Q.*\E(?=x)", false),
        (r"\123", true),
        (r"\1", false),
        (r"\C", true),
        (r"[\C]", false),
        (r"\E", false),
        (r"(?i)^abc$", true),
        (r"(?<=a)b", false),
        (r"[[]", true),
        (r"[]a]", true),
        (r"[[:digit:]]", true),
        (r"\x{1f600}", true),
        (r"\x{}", false),
        (r"\x{41", false),
        (r"\x0z", false),
        (r"\Q\Wd[x]{}+\E\Q.*\E", true),
        (r"[\x5a-\x41]", false),
        (r"\x{41}\\Q", true),
        (r"\Qfoo\E\u0041", false),
        (r"[a&&b]", true),
        (r"[[:bogus:]]", false),
    ];
    #[cfg(feature = "eval")]
    let rule = {
        let m = compile(
            "p/m",
            r#"# parse(s:string) => ?| regex(s) | regex("fallback")
        @export {parse}"#,
        )
        .unwrap();
        styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap()
    };
    for (pat, valid) in cases {
        let source = format!("v := regex({})\n@export {{v}}", json!(pat));
        let r = compile("p/m", &source);
        let value = json!({"pattern":pat});
        if valid {
            let m = r.unwrap_or_else(|e| panic!("{pat}: {e}"));
            assert_eq!(m.values["p/m.v"].value, value);
            #[cfg(feature = "eval")]
            styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
        } else {
            assert_eq!(r.unwrap_err().code, "construction", "{pat}");
        }
        #[cfg(feature = "eval")]
        assert_eq!(
            rule.evaluate("parse", &[json!(pat)], Default::default())
                .unwrap(),
            if valid {
                value
            } else {
                json!({"pattern":"fallback"})
            },
            "{pat}"
        );
    }
}

#[test]
fn callback_target_is_evaluated_before_reordered_argument_bindings() {
    let src = r#"
        __ : Ops := (apply:#(i64):i64)
        # double(n:i64) => n*2
        # pair(a:i64,b:i64) => a*10+b
        ops:Ops := (apply:double)
        # run(n:i64) => [ops] >> #(_slot0) => { <| _slot0.apply(pair(b:n,a:_slot0.apply(n))) }
        answer := run(3)
        @export {answer,run}
    "#;
    let m = compile("p/m", src).unwrap();
    assert_eq!(m.values["p/m.answer"].value, json!([126]));
    #[cfg(feature = "eval")]
    assert_eq!(
        styio_config::runtime::prepare_bytes(&m.canonical_bytes())
            .unwrap()
            .evaluate("run", &[json!(3)], Default::default())
            .unwrap(),
        json!([126])
    );
}
