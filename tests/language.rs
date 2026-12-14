use serde_json::json;
use styio_config::{compile, compile_package};

#[test]
fn frozen_literals_cannot_capture() {
    let src = r#"
__ : Config := (cb: #(i64): i64)
# inc(x:i64) => x+1
cfg: Config := (cb: #(n:i64) => inc(n))
# apply(x:i64) => cfg.cb(x)
n := apply(6)
@export { Config,cfg,n,apply }
"#;
    let m = compile("p/m", src).unwrap();
    assert_eq!(m.values["p/m.n"].value, 7);
    assert!(m.callables["p/m.inc"][0].private);
    #[cfg(feature = "eval")]
    assert_eq!(
        styio_config::runtime::prepare_bytes(&m.canonical_bytes())
            .unwrap()
            .evaluate("apply", &[json!(7)], Default::default())
            .unwrap(),
        8
    );
    let bad =
        "__ : C := (f: #(i64): i64) # make: C := (x: i64) => (f: #(y:i64) => x+y) @export {make,C}";
    assert!(compile("p/m", bad).is_err());
}

#[test]
fn combined_example() {
    let old = include_str!("fixtures/legacy/combined.styio");
    let err = compile("sample/catalog", old).unwrap_err();
    assert_eq!(err.code, "syntax");
    assert_eq!(err.span.start, old.find("?(base_url").unwrap());
    let src = include_str!("fixtures/combined.styio");
    assert_eq!(old.replace(" ?(base_url.scheme == \"https\")", ""), src);
    let module = compile("sample/catalog", src).unwrap();
    assert_eq!(
        module.values["sample/catalog.catalog"].value["schema_version"],
        1
    );
    let halls = &module.values["sample/catalog.catalog"].value["halls"];
    assert_eq!(halls.as_array().unwrap().len(), 3);
    for (i, (id, host, exhibits)) in [
        ("atrium", "museum.example.org", vec!["kite", "bell"]),
        ("wing-oak", "oak.museum.example.org", vec!["kite", "bell"]),
        (
            "wing-elm",
            "elm.museum.example.org",
            vec!["kite", "bell", "vase"],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let entry = if i == 0 {
            json!({"sample/catalog.Entry.WalkIn":{}})
        } else {
            json!({"sample/catalog.Entry.Tour":{"label":"guided"}})
        };
        assert_eq!(
            halls[i],
            json!({
                "id":id,"theme":"art",
                "base_url":{"scheme":"https","host":host,"port":443,"path":if i==0{"/map"}else{"/"}},
                "entry":entry,"poster":{"styio/resource.Env":{"name":if i==0{"DEMO_ATRIUM"}else{"DEMO_WING"}}},"exhibits":exhibits
            })
        );
    }
    assert!(module.callables.is_empty());
    #[cfg(feature = "eval")]
    styio_config::runtime::prepare_bytes(&module.canonical_bytes()).unwrap();
}

#[cfg(feature = "eval")]
#[test]
fn catalog_consumer_requires_https_for_every_hall() {
    use std::{fs, sync::Arc};
    use styio_config::reload::HotReloadStore;

    #[derive(serde::Deserialize)]
    #[serde(try_from = "serde_json::Value")]
    struct Catalog(serde_json::Value);
    impl TryFrom<serde_json::Value> for Catalog {
        type Error = &'static str;
        fn try_from(value: serde_json::Value) -> Result<Self, Self::Error> {
            let halls = value["halls"].as_array().ok_or("expected halls")?;
            if halls.iter().any(|p| p["base_url"]["scheme"] != "https") {
                return Err("HTTPS required");
            }
            Ok(Self(value))
        }
    }
    let dir = std::env::temp_dir().join(format!("styio-catalog-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("styio.toml"), include_str!("fixtures/styio.toml")).unwrap();
    let path = dir.join("entry.styio");
    let src = include_str!("fixtures/combined.styio");
    fs::write(&path, src).unwrap();
    let store = HotReloadStore::<Catalog>::load(&path, "catalog").unwrap();
    let old = store.snapshot();
    assert_eq!(old.value.0["halls"][1]["base_url"]["scheme"], "https");
    fs::write(&path, src.replace("https://{name}", "http://{name}")).unwrap();
    let m = styio_config::compile_file(&path).unwrap();
    let v = &m.values["sample/entry.catalog"].value;
    assert_eq!(v["halls"][1]["base_url"]["scheme"], "http");
    assert_eq!(Catalog::try_from(v.clone()).err(), Some("HTTPS required"));
    assert_eq!(store.reload().err().unwrap().code, "reload-decode");
    assert!(Arc::ptr_eq(&old, &store.snapshot()));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn imports_and_cycles() {
    let mut sources=[
        ("p/types".into(),"__ : Row := (v: i64)\n# inner(x: i64) => x + 2\n# read(r: Row) => inner(r.v)\n@export { Row, read }".into()),
        ("p/main".into(),"@import { p/types }\n# f(r: Row) => read(r)\nv: Row := (v: 1)\n@export { v, f }".into())
    ].into();
    let m = compile_package("p/main", &sources).unwrap();
    assert!(m.types.contains_key("p/types.Row"));
    assert!(m.callables["p/types.read"][0].private && m.callables["p/types.inner"][0].private);
    #[cfg(feature = "eval")]
    assert_eq!(
        styio_config::runtime::prepare_bytes(&m.canonical_bytes())
            .unwrap()
            .evaluate("f", &[json!({"v":2})], Default::default())
            .unwrap(),
        4
    );
    sources.insert("p/types".into(), "@import { p/main } @export {}".into());
    assert_eq!(
        compile_package("p/main", &sources).unwrap_err().code,
        "import-cycle"
    );
}

#[test]
fn choices_patterns_and_order() {
    let src = r#"
__ : Rank := { Low, High }
__ : Limit := { Unlimited, _: u32 }
__ : Msg := { One(limit: Limit), Two(limit: Limit) }
# show(m: Msg) ?= {
    One(limit: n: u32), Two(limit: n: u32) ?(n > 2) => $"high-{n}"
    One(limit), Two(limit) => "other"
}
# pair(x: (bool, list[i64])) ?= { (true, [1, n]) => n _ => 0 }
__ : R := (m: Msg)
# read(r:R) ?= { (m: One(limit: Unlimited)) => true _ => false }
top := max(Rank.Low, High)
low := min(top, Low)
v := show(Msg.Two(4))
a := pair((true,[1,4]))
b := read((m:One(Unlimited)))
@export {v,a,b,show,pair,read,Rank,Limit,Msg,R,top,low}
"#;
    let m = compile("p/m", src).unwrap();
    assert_eq!(m.values["p/m.top"].value, json!({"p/m.Rank.High":{}}));
    assert_eq!(m.values["p/m.low"].value, json!({"p/m.Rank.Low":{}}));
    assert_eq!(m.values["p/m.v"].value, "high-4");
    assert_eq!(m.values["p/m.a"].value, 4);
    assert_eq!(m.values["p/m.b"].value, true);
    #[cfg(feature = "eval")]
    styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
    for bad in ["_: u32, _: f64", r#""auto", _: string"#, "_: bool, _: bool"] {
        assert!(compile("p/m", &format!("__ : T := {{ {bad} }} @export {{ T }}")).is_err());
    }
}

#[test]
fn overloads_updates_and_callbacks() {
    let src = r#"
# f(x: string) => x + "!"
# f(x: i64) => x + 1
__ : Config := (cb: #(i64): i64, tags: dict[string, i64])
base: Config := (cb: f,tags: dict { "a": 1, "b": 2 })
cfg := (..base,tags: dict { ..base.tags, "a": 3 })
a := f(4)
b := cfg.cb(6)
@export {Config,cfg,a,b,f}
"#;
    let m = compile("p/m", src).unwrap();
    assert_eq!(m.values["p/m.a"].value, 5);
    assert_eq!(m.values["p/m.b"].value, 7);
    assert_eq!(m.values["p/m.cfg"].value["tags"], json!({"a":3,"b":2}));
    assert_eq!(m.callables["p/m.f"].len(), 2);
    #[cfg(feature = "eval")]
    styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
    assert!(
        compile(
            "p/m",
            "# f := (x: i64) => x # f(x: string) => x @export { f }"
        )
        .is_err()
    );
}

#[test]
fn full_width_and_rfc_numbers() {
    let src = format!(
        "a: i128 := {} b: u128 := {} c: f64 := 1.0e+21 d: f32 := 0.1 e: f64 := -0.0 @export {{a,b,c,d,e}}",
        i128::MIN,
        u128::MAX
    );
    let m = compile("p/m", &src).unwrap();
    let bytes = String::from_utf8(m.canonical_bytes()).unwrap();
    for v in [
        "-170141183460469231731687303715884105728",
        "340282366920938463463374607431768211455",
        "1e+21",
        "0.10000000149011612",
        "0",
    ] {
        assert!(bytes.contains(&format!("\"value\":{v}}}")), "{bytes}");
    }
    #[cfg(feature = "eval")]
    styio_config::runtime::prepare_bytes(bytes.as_bytes()).unwrap();
}

#[test]
fn independent_errors() {
    let syntax = compile("p/m", "first : := 0\nsecond : := 1\n@export {}").unwrap_err();
    assert_eq!(
        syntax.primaries().map(|d| d.span.line).collect::<Vec<_>>(),
        [1, 2]
    );
    let src = "a: bool := \"λ\"\r\nb: string := 1\n@export {a,b}";
    let e = compile("p/m", src).unwrap_err();
    let spans = e.primaries().map(|e| e.span).collect::<Vec<_>>();
    assert_eq!(spans.len(), 2);
    assert_eq!(&src[spans[0].start..spans[0].end], "\"λ\"");
    assert_eq!((spans[1].line, spans[1].column), (2, 14));
}
