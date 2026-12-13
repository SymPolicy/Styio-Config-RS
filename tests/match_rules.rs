use serde_json::json;
use styio_config::compile;

#[test]
fn ordinary_nullary_rules_share_one_exported_signature() {
    let source = |head: &str| format!("# {head} => 7\nv := Idel()\n@export {{Idel,v}}");
    let m = compile("p/m", &source("Idel")).unwrap();
    let bytes = m.canonical_bytes();
    assert_eq!(
        bytes,
        compile("p/m", &source("Idel()")).unwrap().canonical_bytes()
    );
    assert_eq!(m.values["p/m.v"].value, 7);
    let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["callables"]["p/m.Idel"][0]["params"], json!([]));
    assert_eq!(doc["callables"]["p/m.Idel"][0]["result"], "i64");
    #[cfg(feature = "eval")]
    {
        let p = styio_config::runtime::prepare_bytes(&bytes).unwrap();
        assert_eq!(p.evaluate("Idel", &[], Default::default()).unwrap(), 7);
        assert!(p.evaluate("Idel", &[json!(1)], Default::default()).is_err());
    }
}

#[test]
fn unknown_tags_never_consume_the_input() {
    let prefix = "__ : S := { Idle, Data(n:i64) }\n# f(x:S) ?= { ";
    for (arm, code) in [
        ("Idel => 7", "pattern"),
        ("Idel => 7 Idle => 0 Data(..) => 1", "pattern"),
        ("idel => 7", "pattern"),
        ("S.Idel => 7", "pattern"),
        ("Idel(..) => 7", "pattern"),
        ("# Idel => 7", "syntax"),
        ("# Idel() => 7", "syntax"),
        ("Idle => 7", "non-exhaustive"),
    ] {
        let src = format!("{prefix}{arm} }}\n@export {{S,f}}");
        let e = compile("p/m", &src).unwrap_err();
        assert_eq!(e.code, code, "{arm}");
        if code != "non-exhaustive" {
            assert_eq!(e.span.start, prefix.len(), "{arm}");
        }
    }
}

#[test]
fn recovery_skips_nested_heads_but_reports_independent_errors() {
    for head in ["# Idel", "# Idel()"] {
        let src = format!(
            "__ : S := {{Idle, Data(n:i64)}}\n# f(x:S) ?= {{\n  {head} => 7\n  Idle => 1\n  Data(..) => 2\n}}\nnext : := 0\n@export {{}}"
        );
        let e = compile("p/m", &src).unwrap_err();
        assert_eq!(
            e.primaries()
                .map(|d| (d.code.as_str(), d.span.line, d.span.column))
                .collect::<Vec<_>>(),
            [("syntax", 3, 3), ("syntax", 7, 8)]
        );
    }
}

#[test]
fn tags_bind_fields_without_a_catch_all() {
    let src = r#"
        __ : S := { Idle, Data(n:i64) }
        __ : Other := { Idle, Idel }
        __ : Boxed := { Wrap(s:S) }
        # f(Idle:S) ?= { Idle => 7 Data(n:v) => v }
        # g(x:S) ?= { S.Idle => 7 Data(n) => n }
        # h(x:S) ?= { Idle => 7 Data(..) => 9 }
        # unwrap(x:Boxed) ?= { Wrap(s) => f(s) }
        # named(x:Boxed) ?= { Wrap(s:y) => f(y) }
        v := unwrap(Wrap(Data(9)))
        w := named(Wrap(Idle))
        @export {S,Other,Boxed,f,g,h,unwrap,named,v,w}
    "#;
    let m = compile("p/m", src).unwrap();
    assert_eq!(m.values["p/m.v"].value, 9);
    assert_eq!(m.values["p/m.w"].value, 7);
    #[cfg(feature = "eval")]
    {
        let p = styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
        for f in ["f", "g", "h"] {
            assert_eq!(
                p.evaluate(f, &[json!({"p/m.S.Idle":{}})], Default::default())
                    .unwrap(),
                7
            );
            assert_eq!(
                p.evaluate(f, &[json!({"p/m.S.Data":{"n":9}})], Default::default())
                    .unwrap(),
                9
            );
        }
    }
}

#[test]
fn arm_order_does_not_determine_integer_width() {
    for arms in ["Unlimited => 0 n:u32 => n", "n:u32 => n Unlimited => 0"] {
        let src = |head: &str| {
            format!("__ : L := {{Unlimited,_:u32}}\n# {head}(x:L) ?= {{{arms}}}\n@export {{L,f}}")
        };
        let m = compile("p/m", &src("f")).unwrap();
        assert_eq!(
            m.canonical_bytes(),
            compile("p/m", &src("f:u32 := ")).unwrap().canonical_bytes()
        );
        #[cfg(feature = "eval")]
        {
            let p = styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
            assert_eq!(
                p.evaluate("f", &[json!({"p/m.L.Unlimited":{}})], Default::default())
                    .unwrap(),
                0
            );
            assert_eq!(
                p.evaluate("f", &[json!(u32::MAX)], Default::default())
                    .unwrap(),
                u32::MAX
            );
        }
    }
    let src = "__ : L := {Unlimited,_:u32}\n# f(x:L) ?= {Unlimited => 4294967296 n:u32 => n}\n@export {L,f}";
    assert_eq!(compile("p/m", src).unwrap_err().code, "integer-range");
}
