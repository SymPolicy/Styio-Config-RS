use serde_json::json;
use styio_config::compile;

#[test]
fn explicit_entries_replace_values_not_evaluations() {
    for prefix in ["", "..base, "] {
        let source = |first: &str| {
            format!(
                "base := dict {{ \"k\": 0 }}\nx := dict {{ {prefix}\"k\": {first}, \"k\": 2 }}\n@export {{ x }}"
            )
        };
        let m = compile("demo/entry", &source("1")).unwrap();
        assert_eq!(m.values["demo/entry.x"].value, json!({"k":2}));
        let src = source("1 / 0");
        let e = compile("demo/entry", &src).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.span.start),
            ("arithmetic", src.find('/').unwrap())
        );
    }
    let m = compile(
        "demo/entry",
        r#"
        old := dict {"k": dict {"a": 1}}
        x := dict {..old, "k":dict {"b":2}, "k":dict {"c":3}}
        @export {old,x}
    "#,
    )
    .unwrap();
    assert_eq!(m.values["demo/entry.old"].value, json!({"k":{"a":1}}));
    assert_eq!(m.values["demo/entry.x"].value, json!({"k":{"c":3}}));
}

#[test]
fn record_fields_still_reject_duplicate_labels() {
    for base in ["", "..r, "] {
        let src =
            format!("__ : R := (n:i64)\nr:R := (n:1)\ns:R := ({base}n:1,n:2)\n@export {{R,s}}");
        let e = compile("demo/entry", &src).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.span.start),
            ("duplicate", src.find("n:2").unwrap())
        );
    }
}

#[cfg(feature = "eval")]
#[test]
fn ordered_entry_arrays_are_not_json_object_members() {
    use styio_config::runtime::{Budget, prepare_bytes, validate};
    let m = compile(
        "demo/entry",
        r#"
        base := dict {"k":0}
        # once() => dict {"k":2}
        # repeated() => dict {"k":1,"k":2}
        # dynamic(key:string) => dict {..base,"k":1,key:2}
        # failing(x:i64) => dict {"k":12/x,"k":2}
        @export {base,once,repeated,dynamic,failing}
    "#,
    )
    .unwrap();
    let bytes = m.canonical_bytes();
    validate(&m).unwrap();
    let p = prepare_bytes(&bytes).unwrap();
    assert_eq!(
        p.evaluate("repeated", &[], Budget::default()).unwrap(),
        json!({"k":2})
    );
    for (k, v) in [("k", json!({"k":2})), ("q", json!({"k":1,"q":2}))] {
        assert_eq!(
            p.evaluate("dynamic", &[json!(k)], Budget::default())
                .unwrap(),
            v
        );
    }
    assert_eq!(
        p.evaluate("failing", &[json!(0)], Budget::default())
            .unwrap_err()
            .code,
        "arithmetic"
    );
    let budget = Budget {
        steps: 6,
        ..Budget::default()
    };
    assert_eq!(p.evaluate("once", &[], budget).unwrap(), json!({"k":2}));
    for steps in [6, 7] {
        assert_eq!(
            p.evaluate("repeated", &[], Budget { steps, ..budget })
                .unwrap_err()
                .code,
            "budget"
        );
    }
    assert_eq!(
        p.evaluate("repeated", &[], Budget { steps: 8, ..budget })
            .unwrap(),
        json!({"k":2})
    );
    let forged = String::from_utf8(bytes)
        .unwrap()
        .replace(r#""k":0"#, r#""k":1,"k":0"#);
    assert_eq!(
        prepare_bytes(forged.as_bytes()).unwrap_err().code,
        "canonical"
    );
}
