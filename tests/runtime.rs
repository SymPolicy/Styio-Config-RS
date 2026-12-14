#![cfg(feature = "eval")]

use serde_json::{Value, json};
use styio_config::{
    Module,
    runtime::{Budget, prepare, prepare_bytes, validate},
};

const ARITHMETIC: &[u8] = include_bytes!("fixtures/positive/arithmetic.ir.json");
const CONTEXT: &[u8] = include_bytes!("fixtures/legacy/context_rules.ir.json");

fn module(v: Value) -> Module {
    serde_json::from_value(v).unwrap()
}

#[test]
fn canonical_round_trip_and_public_dispatch() {
    for bytes in [
        ARITHMETIC,
        CONTEXT,
        include_bytes!("fixtures/positive/context_rules.ir.json"),
        include_bytes!("fixtures/positive/product.ir.json"),
        include_bytes!("fixtures/positive/lifecycle.ir.json"),
        include_bytes!("fixtures/positive/empty.ir.json"),
        include_bytes!("fixtures/positive/data.ir.json"),
        include_bytes!("fixtures/positive/references.ir.json"),
        include_bytes!("fixtures/positive/guarded_match.ir.json"),
    ] {
        let prepared = prepare_bytes(bytes).unwrap();
        assert_eq!(prepared.module().canonical_bytes(), bytes);
    }
    let p = prepare_bytes(ARITHMETIC).unwrap();
    let b = Budget::default();
    assert_eq!(
        p.evaluate_serde::<i64>("choose", (true, 40), b).unwrap(),
        42
    );
    assert_eq!(
        p.evaluate(
            "sample/arithmetic.choose",
            &[json!(false), json!(i64::MAX)],
            b
        )
        .unwrap(),
        json!(i64::MAX)
    );
    assert_eq!(
        p.evaluate("adjust", &[json!(7)], b).unwrap_err().code,
        "private"
    );
    assert!(p.evaluate("choose", &[json!(1), json!(0)], b).is_err());
    for budget in [Budget { steps: 0, ..b }, Budget { depth: 0, ..b }] {
        assert!(
            p.evaluate("choose", &[json!(true), json!(1)], budget)
                .is_err()
        );
    }
}

#[test]
fn reject_noncanonical_and_invalid_data() {
    assert!(prepare_bytes(&[ARITHMETIC, b"\n"].concat()).is_err());
    let mut doc: Value = serde_json::from_slice(CONTEXT).unwrap();
    let value = &mut doc["values"]["sample/context_rules.rules"]["value"][0];
    *value = json!({"radius":2,"kind":"note"});
    assert!(prepare_bytes(&serde_json::to_vec(&doc).unwrap()).is_err());
    doc["values"]["sample/context_rules.rules"]["value"][0] = json!({"kind":"note","radius":0});
    assert_eq!(prepare(module(doc)).unwrap_err().code, "guard");
}

#[test]
fn validate_all_branches_before_running() {
    let doc: Value = serde_json::from_slice(ARITHMETIC).unwrap();
    for body in [
        json!({"call":{"fn":"sample/arithmetic.choose","args":[{"param":"yes"},{"param":"x"}]}}),
        json!({"call":{"fn":"styio/read","args":[]}}),
        json!({"op":{"name":"add","type":"i64","args":[]}}),
        json!({"param":"missing"}),
        json!({"lit":{"type":"u8","value":256}}),
        json!({"lit":{"type":"bool","value":false}}),
    ] {
        let mut m = doc.clone();
        m["callables"]["sample/arithmetic.choose"][0]["body"]["if"]["else"] = body;
        assert!(validate(&module(m)).is_err());
    }
}

#[test]
fn overloads_defaults_and_ambiguity() {
    let mut doc = json!({
        "styio_ir":1,"edition":"2026","module":"sample/test","types":{},"values":{},
        "callables":{"sample/test.id":[
            {"params":[{"name":"v","type":"u8","default":1}],"result":"u8","body":{"param":"v"}},
            {"params":[{"name":"v","type":"string"}],"result":"string","body":{"param":"v"}}
        ]}
    });
    let p = prepare(module(doc.clone())).unwrap();
    let b = Budget::default();
    assert_eq!(p.evaluate("id", &[], b).unwrap(), 1);
    assert_eq!(p.evaluate("id", &[json!("abc")], b).unwrap(), "abc");
    let f = &mut doc["callables"]["sample/test.id"][1];
    f["params"][0]["type"] = json!("u16");
    f["result"] = json!("u16");
    let p = prepare(module(doc)).unwrap();
    assert_eq!(
        p.evaluate("id", &[json!(1)], b).unwrap_err().code,
        "overload"
    );
    assert_eq!(p.evaluate("id", &[json!(256)], b).unwrap(), 256);
    let typed = serde_json::from_value(json!({"type":"u16","value":1})).unwrap();
    assert_eq!(p.evaluate_typed("id", &[typed], b).unwrap(), 1);
}

#[test]
fn event_rules_are_repeatable_and_isolated() {
    let source = r#"
__ : Verdict := { Approve, Defer(reason:string), Block(reason:string) }
__ : Severity := { Low, Medium, High }
# severity := (v:Verdict) ?= { Approve => Low Defer(..) => Medium Block(..) => High }
# combine := (a:Verdict,b:Verdict) => max(severity(a),severity(b))
__ : Phase := { Plan, Build, Review, Done, Failed(reason: string) }
__ : Event := { Completed, Rejected(note: string), TimedOut }
# step(p:Phase,e:Event) ?= {
  (Plan, Completed) => Build
  (Build, Completed) => Review
  (Review, Rejected(note)) => Build
  (Review, Completed) => Done
  (_, TimedOut) => Failed(reason:"timeout")
  _ => p
}
@export { Severity, severity, combine, step }
"#;
    let m = styio_config::compile("p/event", source).unwrap();
    let p = prepare_bytes(&m.canonical_bytes()).unwrap();
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                let args = [
                    json!({"p/event.Verdict.Approve":{}}),
                    json!({"p/event.Verdict.Block":{"reason":"stop"}}),
                ];
                assert_eq!(
                    p.evaluate("combine", &args, Budget { steps: 2, depth: 8 })
                        .unwrap_err()
                        .code,
                    "budget"
                );
                assert_eq!(
                    p.evaluate("combine", &args, Budget::default()).unwrap(),
                    json!({"p/event.Severity.High":{}})
                );
                assert_eq!(
                    p.evaluate(
                        "step",
                        &[
                            json!({"p/event.Phase.Plan":{}}),
                            json!({"p/event.Event.TimedOut":{}})
                        ],
                        Budget::default()
                    )
                    .unwrap(),
                    json!({"p/event.Phase.Failed":{"reason":"timeout"}})
                );
            });
        }
    });
}

#[test]
fn updates_recheck_guards_and_untrusted_input() {
    let mut doc: Value = serde_json::from_slice(CONTEXT).unwrap();
    let ty = "sample/context_rules.Selector";
    doc["callables"]["sample/context_rules.change"] = json!([{
        "params":[{"name":"x","type":ty},{"name":"n","type":"u16"}],"result":ty,
        "body":{"update":{"of":{"param":"x"},"fields":{"radius":{"param":"n"}}}}
    }]);
    let m = module(doc);
    let bytes = m.canonical_bytes();
    let p = prepare_bytes(&bytes).unwrap();
    let change = |arg: Value, n: u16| p.evaluate("change", &[arg, json!(n)], Budget::default());
    let arg = json!({"kind":"note","radius":1});
    assert_eq!(change(arg.clone(), 2).unwrap()["radius"], 2);
    assert_eq!(change(arg, 0).unwrap_err().code, "guard");
    assert_eq!(
        change(json!({"kind":"note","radius":0}), 2)
            .unwrap_err()
            .code,
        "guard"
    );
    assert!(change(json!({"kind":"note","radius":1,"extra":true}), 2).is_err());
    assert_eq!(p.module().canonical_bytes(), bytes);
}

#[test]
fn reject_incomplete_match_and_private_callback_injection() {
    let mut doc: Value =
        serde_json::from_slice(include_bytes!("fixtures/positive/lifecycle.ir.json")).unwrap();
    doc["callables"]["sample/lifecycle.decide"][0]["body"]["match"]["arms"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert_eq!(validate(&module(doc)).unwrap_err().code, "non-exhaustive");
    let doc = json!({
        "styio_ir":1,"edition":"2026","module":"sample/test","types":{},"values":{},
        "callables":{
            "sample/test.id":[{"params":[{"name":"v","type":"u8"}],"result":"u8","body":{"param":"v"},"private":true}],
            "sample/test.apply":[{"params":[{"name":"f","type":{"fn":{"params":["u8"],"result":"u8"}}}],
                "result":"u8","body":{"call_value":{"fn":{"param":"f"},"args":[{"lit":{"type":"u8","value":5}}]}}}]
        }
    });
    let p = prepare(module(doc)).unwrap();
    let arg = json!({"styio/ir.FnRef":{"name":"sample/test.id"}});
    assert!(p.evaluate("apply", &[arg], Budget::default()).is_err());
}
