use serde_json::json;
use styio_config::compile;

#[test]
fn implicit_widening_preserves_the_declared_domain() {
    let src = r#"
        # as_int:i64 := (x:N) => x
        # inc(x:N) => x + 1
        # eq(x:N) => 1 == x
        # echo:string := (x:S) => x
        # suffix(x:S) => x + "!"
        # as_text(x:S) => $"{x}"
        # accept(n:i64) => n
        # via(x:N) => accept(x)
        __ : N := {-1,1}
        __ : S := {"x","y"}
        n:N := 1
        i:i64 := n
        s:S := "x"
        t:string := s
        a := inc(n)
        b := suffix(s)
        @export {N,S,n,i,t,a,b,as_int,inc,eq,echo,suffix,as_text,via}
    "#;
    let m = compile("p/m", src).unwrap();
    let bytes = m.canonical_bytes();
    let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["values"]["p/m.n"]["type"], "p/m.N");
    assert_eq!(doc["values"]["p/m.i"], json!({"type":"i64","value":1}));
    assert_eq!(doc["values"]["p/m.t"], json!({"type":"string","value":"x"}));
    assert_eq!(doc["values"]["p/m.a"]["value"], 2);
    assert_eq!(doc["values"]["p/m.b"]["value"], "x!");
    assert_eq!(
        doc["callables"]["p/m.as_int"][0]["body"],
        json!({"param":"x"})
    );
    #[cfg(feature = "eval")]
    {
        let p = styio_config::runtime::prepare_bytes(&bytes).unwrap();
        for (name, arg, result) in [
            ("as_int", json!(-1), json!(-1)),
            ("inc", json!(1), json!(2)),
            ("eq", json!(1), json!(true)),
            ("echo", json!("x"), json!("x")),
            ("suffix", json!("y"), json!("y!")),
            ("as_text", json!("x"), json!("x")),
            ("via", json!(1), json!(1)),
        ] {
            assert_eq!(
                p.evaluate(name, &[arg], Default::default()).unwrap(),
                result
            );
        }
        assert!(
            p.evaluate("as_int", &[json!(2)], Default::default())
                .is_err()
        );
        let mut forged = doc;
        forged["callables"]["p/m.as_int"][0]["params"][0]["type"] = json!("i64");
        forged["callables"]["p/m.as_int"][0]["result"] = json!("p/m.N");
        assert!(styio_config::runtime::validate(&serde_json::from_value(forged).unwrap()).is_err());
    }
}

#[test]
fn no_dynamic_narrowing_or_unchecked_cross_family_conversion() {
    for src in [
        "__ : N := {1,2}\nv:i64 := 1\nx:N := v\n@export {x,N}",
        "__ : N := {1,2}\n# f:N := (x:i64) => x\n@export {f,N}",
        "__ : N := {1,2}\n# f:u32 := (x:N) => x\n@export {f,N}",
        "__ : N := {1,2}\n# f:f64 := (x:N) => x\n@export {f,N}",
        "__ : S := {\"x\",\"y\"}\ns := \"x\"\nx:S := s\n@export {x,S}",
        "__ : N := {1,Other}\n# f:i64 := (x:N) => x\n@export {f,N}",
        "__ : N := {1,2}\n__ : M := {1,2}\n# f:M := (x:N) => x\n@export {f,N,M}",
        "__ : N := {1,2}\nx:N := 3\n@export {x,N}",
    ] {
        assert_eq!(compile("p/m", src).unwrap_err().code, "type", "{src}");
    }
    compile(
        "p/m",
        "__ : N := {1,2}\n# f:N := (x:i64) ?= {1 => 1 _ => 2}\n@export {f,N}",
    )
    .unwrap();
}

#[test]
fn default_integer_options_are_i64_in_source_and_ir() {
    for n in ["9223372036854775808", "-9223372036854775809"] {
        for src in [
            format!("__ : N := {{1,{n}}}\n@export {{N}}"),
            format!("# f(x:{{1,{n}}}) => x\n@export {{f}}"),
        ] {
            let e = compile("p/m", &src).unwrap_err();
            assert_eq!(e.code, "integer-range");
            assert_eq!(e.span.start, src.find(n).unwrap());
        }
    }
    let m=compile("p/m","__ : N := {-9223372036854775808,9223372036854775807}\nx:N := 9223372036854775807\nv:u128 := 18446744073709551616\n@export {N,x,v}").unwrap();
    assert_eq!(m.values["p/m.x"].value, i64::MAX);
    #[cfg(feature = "eval")]
    {
        let bytes = m.canonical_bytes();
        styio_config::runtime::prepare_bytes(&bytes).unwrap();
        let bad = String::from_utf8(bytes)
            .unwrap()
            .replace("9223372036854775807", "9223372036854775808");
        assert!(styio_config::runtime::prepare_bytes(bad.as_bytes()).is_err());
    }
}
