use super::Node;
use serde_json::json;
use std::cell::RefCell;

thread_local! {
    static EVENTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}
pub(super) fn observe(node: &Node) {
    let event = match node {
        Node::Call { name, .. } => name.strip_prefix("p/m.").unwrap_or(name),
        Node::Local(name) => name,
        _ => return,
    };
    EVENTS.with_borrow_mut(|v| v.push(event.to_owned()));
}
fn take() -> Vec<String> {
    EVENTS.with_borrow_mut(std::mem::take)
}

#[test]
fn range_preflight_matches_wire_size() {
    for (a, b) in [
        (i64::MIN, i64::MIN + 2),
        (-105, -98),
        (-11, 10),
        (0, 0),
        (1, 0),
        (9, 101),
        (i64::MAX - 1, i64::MAX),
    ] {
        let values: Vec<_> = (a..=b).collect();
        assert_eq!(
            super::range_bytes(a, b, values.len()),
            serde_json::to_vec(&values).unwrap().len()
        );
    }
}

#[test]
fn source_order_and_snapshot_reads() {
    let prefix = r#"
    # first(n:i64) => n
    # second(n:i64) => n+1
    # third(n:i64) => n+2
    # source(n:i64) => [n,n+1]
    # pulse(n:i64) => n*2
    # base(n:i64) => dict {"k":n}
    # key1(n:i64) => "k"
    # key2(n:i64) => "k"
    "#;
    for (body, want, events) in [
        (
            "first(n)+second(n)*third(n)",
            json!(7),
            "first second third",
        ),
        (
            "third(n)*second(n)+first(n)",
            json!(7),
            "third second first",
        ),
        (
            "[first(n),..source(n),second(n)]",
            json!([1, 1, 2, 2]),
            "first source second",
        ),
        (
            "[..source(n),first(n),second(n)]",
            json!([1, 2, 1, 2]),
            "source first second",
        ),
        (
            "source(n) >> #(x) => { <| pulse(x) }",
            json!([2, 4]),
            "source pulse x pulse x",
        ),
        (
            "source(n)\n >> #(x) => { <| x+x }",
            json!([2, 4]),
            "source x x x x",
        ),
        (
            "{ tmp := first(n)\n <| tmp+tmp }",
            json!(2),
            "first tmp tmp",
        ),
        (
            "{ tmp := first(n)\n <| second(n)+tmp }",
            json!(3),
            "first second tmp",
        ),
        ("?(true) => first(n) | second(n)", json!(1), "first"),
        (
            "{ tmp := first(n)\n <| (tmp,$\"{tmp}\") }",
            json!([1, "1"]),
            "first tmp tmp",
        ),
        ("?(false) => first(n) | second(n)", json!(2), "second"),
        (
            "dict {..base(n),key1(n):first(n),key2(n):second(n)}",
            json!({"k":2}),
            "base key1 first key2 second",
        ),
    ] {
        let src =
            format!("{prefix}# run(n:i64) => {body}\nanswer := run(1)\n@export {{run,answer}}");
        take();
        let m = crate::compile("p/m", &src).unwrap_or_else(|e| panic!("{body}: {e}"));
        assert_eq!(m.values["p/m.answer"].value, want);
        assert_eq!(take().join(" "), format!("run {events}"), "{body}");
        #[cfg(feature = "eval")]
        {
            let rule = crate::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
            assert_eq!(
                rule.evaluate("run", &[json!(1)], Default::default())
                    .unwrap(),
                want
            );
            assert_eq!(take().join(" "), events, "{body}");
        }
    }
}
