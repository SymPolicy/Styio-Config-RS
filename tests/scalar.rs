use serde_json::json;
use styio_config::compile;

#[test]
fn constructors_emit_canonical_objects() {
    for (expr, expected) in [
        (
            r#"duration("1d2h3m4s1005ms6us7ns")"#,
            json!({"seconds":93785,"nanos":5006007}),
        ),
        (
            r#"timestamp("1970-01-01T00:59:59.125+01:00")"#,
            json!({"seconds":-1,"nanos":125000000}),
        ),
        (
            r#"time_zone("Europe/Berlin")"#,
            json!({"name":"Europe/Berlin"}),
        ),
        (
            r#"time_window("UTC", "22:00", "06:00:05")"#,
            json!({"zone":{"name":"UTC"},"start":{"seconds":79200,"nanos":0},"end":{"seconds":21605,"nanos":0}}),
        ),
        (
            r#"url("HTTPS://BÜCHER.example?q=a#f")"#,
            json!({"scheme":"https","host":"xn--bcher-kva.example","port":443,"path":"/","query":"q=a","fragment":"f"}),
        ),
        (
            r#"url("https://example.org:8443/a")"#,
            json!({"scheme":"https","host":"example.org","port":8443,"path":"/a"}),
        ),
        (
            r#"uuid("12345678-9ABC-DEF0-1234-56789ABCDEF0")"#,
            json!({"uuid":"12345678-9abc-def0-1234-56789abcdef0"}),
        ),
        (r#"byte_size("512MiB")"#, json!({"bytes":536870912})),
        (r#"byte_size("512MB")"#, json!({"bytes":512000000})),
        (
            r#"regex("(?i)^abc[0-9]+$")"#,
            json!({"pattern":"(?i)^abc[0-9]+$"}),
        ),
        (r#"glob("src/**/*.rs")"#, json!({"pattern":"src/**/*.rs"})),
    ] {
        let src = format!("v := {expr}\n@export {{ v }}");
        let module = compile("sample/settings", &src).unwrap_or_else(|err| panic!("{expr}: {err}"));
        assert_eq!(
            module.values["sample/settings.v"].value.to_string(),
            expected.to_string(),
            "{expr}"
        );
        #[cfg(feature = "eval")]
        styio_config::runtime::prepare(module).unwrap();
    }
}

#[test]
fn malformed_constants_fail_closed() {
    for expr in [
        r#"duration("")"#,
        r#"duration("30 seconds")"#,
        r#"duration("1s2m")"#,
        r#"duration("1m1m")"#,
        r#"duration("-1s")"#,
        r#"duration("18446744073709551615d")"#,
        r#"timestamp("2026-11-28T09:30:00")"#,
        r#"timestamp("2026-02-29T00:00:00Z")"#,
        r#"timestamp("2026-11-28T09:30:00.1234567891Z")"#,
        r#"time_zone("Unknown/Zone")"#,
        r#"time_window("UTC", "9:00", "10:00")"#,
        r#"time_window("UTC", "23:00", "24:00")"#,
        r#"time_window("UTC", "00:00", "00:00:60")"#,
        r#"url("https:example.org")"#,
        r#"url("https:///path")"#,
        r#"url("https://@example.org")"#,
        r#"url("https://example.org/%xx")"#,
        r#"uuid("123456789abcdef0123456789abcdef0")"#,
        r#"byte_size("+1B")"#,
        r#"byte_size("1kb")"#,
        r#"byte_size("18446744073709551615TiB")"#,
        r#"regex("(?=x)")"#,
        r#"regex("x{1001}")"#,
        r#"regex("x++")"#,
        r#"glob("src/[")"#,
        r#"?| duration("bad") | duration("1m")"#,
    ] {
        let src = format!("v := {expr}\n@export {{ v }}");
        let err = compile("sample/settings", &src).expect_err(expr);
        assert_eq!(err.code, "construction", "{expr}: {err}");
    }
}

#[test]
fn user_information_is_not_echoed() {
    let src = r#"v := url("https://private-user@example.org")
@export { v }"#;
    let err = compile("sample/settings", src).unwrap_err();
    assert_eq!(err.code, "construction");
    assert!(!err.message.contains("private-user"));
}

#[cfg(feature = "eval")]
#[test]
fn reject_forged_scalar_ir() {
    for (expr, forged) in [
        (r#"duration("1s")"#, json!({"seconds":1,"nanos":1000000000})),
        (
            r#"timestamp("1970-01-01T00:00:00Z")"#,
            json!({"seconds":0,"nanos":0,"extra":false}),
        ),
        (r#"time_zone("UTC")"#, json!({"name":"Unknown/Zone"})),
        (
            r#"time_window("UTC", "22:00", "06:00")"#,
            json!({"zone":{"name":"UTC"},"start":{"seconds":86400,"nanos":0},"end":{"seconds":0,"nanos":0}}),
        ),
        (
            r#"url("https://example.org")"#,
            json!({"scheme":"https","host":"EXAMPLE.ORG","port":443,"path":"/"}),
        ),
        (
            r#"uuid("12345678-9abc-def0-1234-56789abcdef0")"#,
            json!({"uuid":"12345678-9ABC-DEF0-1234-56789ABCDEF0"}),
        ),
        (r#"byte_size("1B")"#, json!({"bytes":-1})),
        (r#"regex("^a")"#, json!({"pattern":"(?=x)"})),
        (r#"glob("src/*")"#, json!({"pattern":"["})),
    ] {
        let src = format!("v := {expr}\n@export {{ v }}");
        let mut module = compile("sample/settings", &src).unwrap();
        module.values.get_mut("sample/settings.v").unwrap().value = forged;
        assert!(styio_config::runtime::prepare(module).is_err(), "{expr}");
    }
}
