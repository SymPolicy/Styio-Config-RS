use serde_json::{Value, json};
use styio_config::{compile, compile_with_manifest};

#[test]
fn edition_uses_the_toml_value_span() {
    for (token, code) in [
        ("\"2099\"", "edition"),
        ("'2099'", "edition"),
        ("2099", "manifest"),
        ("false", "manifest"),
        ("[2026]", "manifest"),
    ] {
        let prefix =
            "# edition = \"2099\" 版本\r\n\r\n[package]\r\nname = 'demo'\r\n  edition   =  ";
        let text = format!("{prefix}{token} # edition = '2026'");
        let e = compile_with_manifest(&text, "entry.styio", "").unwrap_err();
        assert_eq!(e.code, code);
        assert_eq!((e.span.line, e.span.column), (5, 16), "{token}");
        assert_eq!(
            (e.span.start, e.span.end),
            (prefix.len(), prefix.len() + token.len())
        );
    }
    let text = "package = { name = 'démo', edition = 'wrong' }";
    let e = compile_with_manifest(text, "entry.styio", "").unwrap_err();
    assert_eq!(e.code, "edition");
    assert_eq!((e.span.line, e.span.column), (1, 38));
    assert_eq!(&text[e.span.start..e.span.end], "'wrong'");
}

#[test]
fn repeated_tag_names_point_to_the_second_tag_only() {
    for source in [
        "__ : Signal := { Idle, Idle }\n@export {Signal}",
        "__ : Signal := { Idle, Busy,\n /// 重复\n  Idle(n:i64) }\n@export {Signal}",
    ] {
        let e = compile("demo/entry", source).unwrap_err();
        assert_eq!(e.code, "duplicate");
        assert_eq!(e.primaries().count(), 1);
        let start = source.rfind("Idle").unwrap();
        assert_eq!((e.span.start, e.span.end), (start, start + 4));
    }
}

#[test]
fn dictionary_key_error_points_at_key_type() {
    let src = "x: dict[u16,bool] := dict {}\n@export {x}";
    let e = compile("demo/entry", src).unwrap_err();
    assert_eq!(e.code, "type");
    assert_eq!(&src[e.span.start..e.span.end], "u16");
}

#[test]
fn guard_inputs_are_not_pattern_locals() {
    let src = "__ : Range := { Interval(low:i64,high:i64 ?(low < high)) }\n# choose(x:i64) ?= { y => y }\n# make:Range := (low:i64,high:i64) => Interval(low:low,high:high)\nr:Range := Interval(low:1,high:2)\n@export {Range,r,choose,make}";
    let m = compile("demo/entry", src).unwrap();
    let bytes = m.canonical_bytes();
    let doc: Value = serde_json::from_slice(&bytes).unwrap();
    let guard = &doc["types"]["demo/entry.Range"]["sum"]["options"][0]["fields"][1]["guard"];
    assert_eq!(
        guard["op"]["args"],
        json!([{"param":"low"},{"param":"high"}])
    );
    assert_eq!(guard["op"]["type"], "bool");
    assert_eq!(
        doc["callables"]["demo/entry.choose"][0]["body"]["match"]["arms"][0]["body"],
        json!({"local":"y"})
    );
    assert_eq!(
        compile("demo/entry", &src.replace("high:2", "high:0"))
            .unwrap_err()
            .code,
        "guard"
    );
    #[cfg(feature = "eval")]
    {
        use styio_config::runtime::{prepare_bytes, validate};
        validate(&m).unwrap();
        let p = prepare_bytes(&bytes).unwrap();
        assert_eq!(p.module().canonical_bytes(), bytes);
        assert_eq!(
            p.evaluate("choose", &[json!(7)], Default::default())
                .unwrap(),
            7
        );
        assert_eq!(
            p.evaluate("make", &[json!(1), json!(2)], Default::default())
                .unwrap(),
            json!({"demo/entry.Range.Interval":{"low":1,"high":2}})
        );
        assert_eq!(
            p.evaluate("make", &[json!(3), json!(2)], Default::default())
                .unwrap_err()
                .code,
            "guard"
        );
        let mut bad = doc;
        bad["types"]["demo/entry.Range"]["sum"]["options"][0]["fields"][1]["guard"]["op"]["args"]
            [0] = json!({"local":"low"});
        assert!(validate(&serde_json::from_value(bad).unwrap()).is_err());
    }
}
