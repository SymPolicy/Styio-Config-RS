use serde_json::json;
use styio_config::{compile, compile_package};

const QUEUE: &str = "queue.concurrency = 4\nqueue.batch_size = 32";

#[test]
fn groups_are_inferred_in_source_order_and_fields_are_read_once() {
    let src = r#"workers = 8
server.port = 8080
queue.concurrency = workers
server.host = "localhost"
queue.batch_size = workers * 4
cache.capacity = queue.batch_size * 32
queue.limit = ?(workers > 4) => 64 | 32
cache.other = ?(workers < 4) => 1 / 0 | cache.capacity"#;
    let m = compile("demo/entry", src).unwrap();
    assert_eq!(m.values.len(), 3);
    assert_eq!(m.types.len(), 3);
    assert_eq!(
        m.values["demo/entry.queue"].value,
        json!({"concurrency":8,"batch_size":32,"limit":64})
    );
    assert_eq!(
        m.values["demo/entry.cache"].value,
        json!({"capacity":1024,"other":1024})
    );
    assert_eq!(
        m.values["demo/entry.server"].value.to_string(),
        r#"{"port":8080,"host":"localhost"}"#
    );
    let bytes = m.canonical_bytes();
    let ir: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        ir["values"]["demo/entry.server"]["type"],
        "demo/entry.StyioConfig_server"
    );
    assert_eq!(
        ir["types"]["demo/entry.StyioConfig_server"]["record"]["fields"],
        json!([{"name":"port","type":"i64"},{"name":"host","type":"string"}])
    );
    #[cfg(feature = "eval")]
    assert_eq!(
        styio_config::runtime::prepare_bytes(&bytes)
            .unwrap()
            .module()
            .canonical_bytes(),
        bytes
    );
    let selected = compile("demo/entry", &format!("{src}\n@export {{ cache }}")).unwrap();
    assert_eq!(selected.values.len(), 1);
    assert_eq!(selected.types.len(), 1);
    assert_eq!(selected.values["demo/entry.cache"].value["capacity"], 1024);
}

#[test]
fn grouped_settings_accept_existing_calls_and_imports() {
    let mut files = std::collections::BTreeMap::from([
        ("demo/lib".into(), format!("# pack := (a:i64,b:i64) => a*10+b\n{QUEUE}\n@export {{ queue, pack }}")),
        ("demo/entry".into(), "@import { demo/lib }\nb = 9\ncache.n = pack(b = 2, a = b)\ncache.m = queue.batch_size + b".into()),
    ]);
    let m = compile_package("demo/entry", &files).unwrap();
    assert_eq!(m.values["demo/entry.cache"].value, json!({"n":92,"m":41}));
    files.insert(
        "demo/entry".into(),
        "@import { demo/lib }\nqueue.x = 2".into(),
    );
    let e = compile_package("demo/entry", &files).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.span.line, e.span.column),
        ("duplicate", 2, 1)
    );
}

#[test]
fn helpers_follow_written_order_and_stay_private() {
    let m = compile("demo/entry", "q.a = 2\nn = 4\nq.b = n * q.a").unwrap();
    assert_eq!(m.values.len(), 1);
    assert_eq!(m.values["demo/entry.q"].value, json!({"a":2,"b":8}));
    assert!(compile("demo/entry", "q.a = n\nn = 4").is_err());
    assert!(compile("demo/entry", "n = 4\nq.a = n\n@export { n }").is_err());
}

#[test]
fn grouped_errors_point_to_the_offending_token() {
    for (src, code, line, column) in [
        ("q.a = 1\nq.a = 2", "duplicate", 2, 3),
        ("q.a = q.b\nq.b = 1", "unknown-field", 1, 9),
        ("q.a = r.b\nr.b = 1", "name", 1, 7),
        ("q = 1\nq.a = 2", "duplicate", 2, 1),
        ("q.a = 1\nq = 2", "duplicate", 2, 1),
        ("x = 8\nx = 8\nq.n = x", "duplicate", 2, 1),
        ("q.a = 1\nx = 2\nx = 3", "duplicate", 3, 1),
        ("q.a = 1\nq := 2", "duplicate", 2, 1),
        ("q := 1\nq.a = 2", "duplicate", 2, 1),
        ("q.a.b = 2", "syntax", 1, 4),
        ("q.a = q.   missing", "unknown-field", 1, 12),
    ] {
        let e = compile("demo/entry", src).unwrap_err();
        assert_eq!(
            (e.code.as_str(), e.span.line, e.span.column),
            (code, line, column),
            "{src}"
        );
    }
}

#[test]
fn invalid_groups_never_overwrite_or_truncate() {
    for src in [
        "q.a = q.a",
        "x = 2\n@export { x }",
        "x := 1",
        "q.a = 2\nStyioConfig_q := 3",
        "q.a = 2\nx: StyioConfig_q := (a:3)",
        "q.a = 2\n@export { StyioConfig_q }",
        "q.a = 2\nStyioConfig_q.b = 3",
        "x = 2\nx = 3\nq.a = x",
        "q.a = missing",
        "q.a = 1 / 0\nq.a = 2",
    ] {
        assert!(compile("demo/entry", src).is_err(), "{src}");
    }
    for src in [
        "__ : Queue := (concurrency: u16 ?(concurrency > 0), batch_size: u16 ?(batch_size > 0),)\nqueue: Queue := (concurrency: 4, batch_size: 32)\n@export { Queue, queue }",
        "__ : Settings := (value: i64 ?(value > 0))\n@export { Settings }",
    ] {
        let err = compile("demo/entry", src).unwrap_err();
        assert_eq!(err.code, "syntax");
        assert_eq!(&src[err.span.start..err.span.end], "?");
    }
    assert_eq!(
        compile("demo/entry", "q.a = 1 / 0\nq.b = 2 / 0")
            .unwrap_err()
            .span
            .line,
        1
    );
    assert!(compile("demo/entry", "x := 1\n@export { x }").is_ok());
}

#[cfg(feature = "eval")]
#[test]
fn host_validates_one_complete_group_before_swapping() {
    use std::{fs, num::NonZeroUsize, sync::Arc};
    use styio_config::{compile_file, reload::HotReloadStore};
    #[derive(serde::Deserialize)]
    struct Queue {
        concurrency: NonZeroUsize,
        batch_size: NonZeroUsize,
    }
    let root = std::env::temp_dir().join(format!("styio-dotted-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("styio.toml"), include_str!("fixtures/styio.toml")).unwrap();
    let path = root.join("queue.styio");
    fs::write(&path, QUEUE).unwrap();
    let store = HotReloadStore::<Queue>::load(&path, "queue").unwrap();
    let first = store.snapshot();
    let values = |q: &Queue| (q.concurrency.get(), q.batch_size.get());
    assert_eq!(values(&first.value), (4, 32));
    for (src, field) in [
        (
            "queue.concurrency = 0\nqueue.batch_size = 99",
            "queue.concurrency",
        ),
        (
            "queue.concurrency = 7\nqueue.batch_size = 0",
            "queue.batch_size",
        ),
        (
            "queue.concurrency = 7\nqueue.batch_size = \"private-text\"",
            "queue.batch_size",
        ),
        (
            "queue.concurrency = 7\nqueue.batch_szie = 32",
            "queue.batch_szie",
        ),
        ("queue.concurrency = 7", "queue"),
    ] {
        fs::write(&path, src).unwrap();
        compile_file(&path).unwrap();
        let err = store.reload().err().unwrap();
        assert_eq!(err.code, "reload-decode");
        assert!(err.message.contains(field), "{err}");
        assert!(!err.message.contains("private-text"));
        assert!(Arc::ptr_eq(&first, &store.snapshot()));
    }
    fs::write(&path, "queue.concurrency = 70000\nqueue.batch_size = 32").unwrap();
    let next = store.reload().unwrap();
    assert_eq!(next.generation, 2);
    assert_eq!(values(&next.value), (70000, 32));
    assert_eq!(values(&first.value), (4, 32));
    fs::remove_dir_all(root).unwrap();
}
