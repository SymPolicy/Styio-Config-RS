use styio_config::{compile, compile_with_manifest};

#[test]
fn protocol_names_match_untrusted_ir_boundaries() {
    for (limit, module, template, code) in [
        (255, "p/m", "NAME := 1 @export { NAME }", "size"),
        (255 - "StyioConfig_".len(), "p/m", "NAME.value = 1", "size"),
        (
            128,
            "p/m",
            "x := @secret(\"NAME\") @export { x }",
            "reference",
        ),
        (512 - 2, "p/NAME", "x := 1 @export { x }", "module-id"),
        (63, "NAME/m", "x := 1 @export { x }", "module-id"),
    ] {
        let name = "a".repeat(limit);
        let id = module.replace("NAME", &name);
        let src = template.replace("NAME", &name);
        let longer = format!("{name}a");
        let ir = compile(&id, &src).unwrap();
        assert_eq!(ir.module, id);
        let error = compile(
            &module.replace("NAME", &longer),
            &template.replace("NAME", &longer),
        )
        .unwrap_err();
        assert_eq!(error.code, code);
        #[cfg(feature = "eval")]
        {
            use styio_config::runtime::prepare_bytes;
            let valid = String::from_utf8(ir.canonical_bytes()).unwrap();
            prepare_bytes(valid.as_bytes()).unwrap();
            let invalid = valid.replace(&name, &longer);
            assert!(prepare_bytes(invalid.as_bytes()).is_err());
        }
    }
    let env = format!("x := @env(\"{}\") @export {{ x }}", "A".repeat(129));
    compile("p/m", &env).unwrap();
}

#[test]
fn source_and_manifest_have_separate_inclusive_limits() {
    let mut source = "@export {} //".to_owned();
    source.push_str(&"x".repeat((16 << 20) - source.len()));
    compile("p/m", &source).unwrap();
    source.push('x');
    assert_eq!(compile("p/m", &source).unwrap_err().code, "size");
    assert_eq!(compile("invalid", &source).unwrap_err().code, "module-id");

    let mut manifest = include_str!("fixtures/styio.toml").to_owned();
    manifest.push_str(&" ".repeat(64 * 1024 - manifest.len()));
    compile_with_manifest(&manifest, "entry.styio", "@export {}").unwrap();
    manifest.push(' ');
    let err = compile_with_manifest(&manifest, "entry.styio", "@export {}").unwrap_err();
    assert_eq!(err.code, "manifest");
}
