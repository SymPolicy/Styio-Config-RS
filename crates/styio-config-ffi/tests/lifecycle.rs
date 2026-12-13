use std::{ptr, slice};
use styio_config_ffi::*;

fn input(bytes: &[u8]) -> Input {
    Input {
        data: bytes.as_ptr(),
        len: bytes.len(),
    }
}

unsafe fn take(bytes: Bytes) -> Vec<u8> {
    assert!(!bytes.data.is_null());
    let value = unsafe { slice::from_raw_parts(bytes.data, bytes.len) }.to_vec();
    unsafe { styio_config_bytes_free(bytes) };
    value
}

#[test]
fn compiled_snapshot_survives_failed_calls_and_bytes_outlive_snapshot() {
    unsafe {
        let source = "# echo : i64 := (n: i64) => n\n@export { echo }";
        let loaded = styio_config_compile(input(b"sample/demo"), input(source.as_bytes()));
        assert!(loaded.error.data.is_null());
        assert!(!loaded.snapshot.is_null());
        let name = input(b"sample/demo.echo");
        for (args, steps) in [("{}", 100), ("[7]", 0), ("[false]", 100)] {
            let result =
                styio_config_call(loaded.snapshot, name, input(args.as_bytes()), steps, 32);
            assert!(result.value.data.is_null());
            let error: serde_json::Value = serde_json::from_slice(&take(result.error)).unwrap();
            assert!(error["code"].is_string());
        }
        let result =
            styio_config_call(loaded.snapshot, name, input(b"[9007199254740993]"), 100, 32);
        assert!(result.error.data.is_null());
        let ir = styio_config_snapshot_bytes(loaded.snapshot);
        assert!(ir.error.data.is_null());
        styio_config_snapshot_free(loaded.snapshot);
        assert_eq!(take(result.value), b"9007199254740993");
        assert_eq!(
            take(ir.value),
            styio_config::compile("sample/demo", source)
                .unwrap()
                .canonical_bytes()
        );
        styio_config_bytes_free(ir.error);
    }
}

#[test]
fn serialized_arguments_allow_exactly_sixteen_mib_before_decoding() {
    let mut args = b"[7]".to_vec();
    args.resize(16 << 20, b' ');
    unsafe {
        let source = b"# echo : i64 := (n: i64) => n\n@export { echo }";
        let loaded = styio_config_compile(input(b"sample/demo"), input(source));
        assert!(!loaded.snapshot.is_null());
        let name = input(b"sample/demo.echo");
        let ok = styio_config_call(loaded.snapshot, name, input(&args), 100, 32);
        assert!(ok.error.data.is_null());
        assert_eq!(take(ok.value), b"7");
        args.push(0xff);
        let bad = styio_config_call(loaded.snapshot, input(&[0xff]), input(&args), 100, 32);
        assert!(bad.value.data.is_null());
        assert_eq!(take(bad.error), br#"{"code":"size"}"#);
        styio_config_snapshot_free(loaded.snapshot);
    }
}

#[test]
fn file_loader_round_trip_and_redaction() {
    unsafe {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/positive/lifecycle.styio"
        );
        let loaded = styio_config_compile_file(input(path.as_bytes()));
        assert!(!loaded.snapshot.is_null());
        let ir = styio_config_snapshot_bytes(loaded.snapshot);
        assert_eq!(
            take(ir.value),
            styio_config::compile_file(path).unwrap().canonical_bytes()
        );
        styio_config_snapshot_free(loaded.snapshot);
        let bad = styio_config_compile_file(input(b"hidden/not-here.styio"));
        assert!(bad.snapshot.is_null());
        let error = String::from_utf8(take(bad.error)).unwrap();
        assert!(!error.contains("hidden"));
        assert!(error.contains("span"));
    }
}

#[test]
fn invalid_inputs_return_owned_errors() {
    unsafe {
        for source in [
            Input {
                data: ptr::null(),
                len: 1,
            },
            input(&[0xff]),
            input(b"hidden :="),
        ] {
            let bad = styio_config_compile(input(b"sample/demo"), source);
            assert!(bad.snapshot.is_null());
            assert!(
                !String::from_utf8(take(bad.error))
                    .unwrap()
                    .contains("hidden")
            );
        }
        let bad = styio_config_snapshot_bytes(ptr::null());
        assert!(bad.value.data.is_null());
        assert_eq!(take(bad.error), br#"{"code":"null-snapshot"}"#);
        styio_config_snapshot_free(ptr::null_mut());
    }
}
