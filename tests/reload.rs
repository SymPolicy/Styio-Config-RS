#![cfg(feature = "eval")]

use serde::Deserialize;
use std::{fs, sync::Arc};
use styio_config::reload::HotReloadStore;

#[derive(Deserialize)]
struct Config {
    limit: u8,
}

#[test]
fn last_good_data_and_rules_stay_pinned() {
    let root = std::env::temp_dir().join(format!("styio-reload-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let path = root.join("settings.styio");
    fs::write(root.join("styio.toml"), include_str!("fixtures/styio.toml")).unwrap();
    let write = |fields: &str, values: &str| {
        fs::write(&path, format!("__ : Settings := ({fields})\nconfig: Settings := ({values})\n@export {{ Settings, config }}")).unwrap();
    };
    write("limit: u16, note?: string", "limit: 3");
    let store = HotReloadStore::<Config>::load(&path, "config").unwrap();
    let first = store.snapshot();
    assert_eq!(first.generation, 1);
    write("limit: u16, note?: string", "limit: 4, note: \"hidden\"");
    let reject = |code: &str| {
        let error = store.reload().err().unwrap();
        assert_eq!(error.code, code);
        assert!(error.file.is_none());
        assert!(!error.message.contains("hidden"));
        assert!(Arc::ptr_eq(&first, &store.snapshot()));
    };
    reject("reload-decode");
    write("limit: u16, note?: string", "limit: 300");
    reject("reload-decode");
    fs::write(&path, "hidden := 1\n@export { hidden }").unwrap();
    reject("reload-export");
    fs::write(&path, "config := (").unwrap();
    reject("syntax");
    fs::write(&path, "config: bool := 5 @export { config }").unwrap();
    reject("type");
    write("limit: u16 ?(limit > 0)", "limit: 0");
    reject("syntax");
    fs::write(&path, "# bad(x:i64) => bad(x) @export {bad}").unwrap();
    reject("cycle");
    fs::remove_file(&path).unwrap();
    reject("io");
    write("limit: u16, note?: string", "limit: 7");
    let second = store.reload().unwrap();
    assert_eq!(
        (first.value.limit, second.value.limit, second.generation),
        (3, 7, 2)
    );
    assert_eq!(
        first.prepared.module().values["sample/settings.config"].value["limit"],
        3
    );
    assert!(Arc::ptr_eq(&second, &store.snapshot()));
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                store.reload().unwrap();
            });
        }
    });
    assert_eq!(store.snapshot().generation, 6);
    let newer = store.reload_generation(10).unwrap();
    assert_eq!(newer.generation, 10);
    fs::remove_file(&path).unwrap();
    assert!(Arc::ptr_eq(&newer, &store.reload_generation(9).unwrap()));
    assert!(store.reload_generation(11).is_err());
    assert!(Arc::ptr_eq(&newer, &store.snapshot()));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn host_entry_override_is_explicit_and_redacted() {
    let path = "tests/fixtures/positive/lifecycle.styio";
    type Store = HotReloadStore<serde_json::Value>;
    assert!(Store::load_with_env(path, "sample", "STYIO_TEST_UNSET_OVERRIDE_32CA").is_ok());
    assert!(Store::load_with_env(path, "sample", "BAD=KEY").is_err());
    // Cargo supplies a directory, never a valid module, without mutating global state.
    let error = Store::load_with_env(path, "sample", "CARGO_MANIFEST_DIR")
        .err()
        .unwrap();
    assert!(error.file.is_none());
    assert_eq!(error.message, "configuration rejected");
}
