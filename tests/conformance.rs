use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use styio_config::{Span, compile, compile_with_manifest, ir::Module};

fn fixtures(group: &str) -> Vec<(String, String, PathBuf)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(group);
    let files: BTreeSet<_> = fs::read_dir(root)
        .unwrap()
        .map(|d| d.unwrap().path())
        .collect();
    let suffix = if group == "positive" {
        "ir.json"
    } else {
        "diagnostic.json"
    };
    let cases: Vec<_> = files
        .iter()
        .filter(|p| p.extension().unwrap() == "styio")
        .map(|p| {
            let name = p.file_stem().unwrap().to_str().unwrap().into();
            (
                name,
                fs::read_to_string(p).unwrap(),
                p.with_extension(suffix),
            )
        })
        .collect();
    assert!(!cases.is_empty());
    assert_eq!(files.len(), cases.len() * 2);
    cases
}
#[test]
fn canonical_snapshots() {
    for (name, src, expected) in fixtures("positive") {
        let id = format!("sample/{name}");
        let m = compile(&id, &src).unwrap_or_else(|e| panic!("{name}: {e}"));
        let bytes = fs::read(expected).unwrap();
        assert_eq!(
            String::from_utf8(m.canonical_bytes()).unwrap(),
            String::from_utf8(bytes.clone()).unwrap(),
            "{name}"
        );
        let parsed: Module = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed.canonical_bytes(), bytes, "{name}: serde round trip");
        assert_eq!(
            compile(&id, &src).unwrap().digest_sha256(),
            parsed.digest_sha256()
        );
    }
}
#[derive(Deserialize)]
struct Expected {
    code: String,
    span: Span,
}
#[test]
fn diagnostic_snapshots() {
    let mut mismatches = Vec::new();
    for (name, src, expected) in fixtures("negative") {
        let e = compile(&format!("sample/{name}"), &src).expect_err(&name);
        let want: Expected = serde_json::from_slice(&fs::read(expected).unwrap()).unwrap();
        if (e.code.clone(), e.span) != (want.code.clone(), want.span) {
            mismatches.push(format!(
                "{name}: got {e} {:?}, expected {} {:?}",
                e.span, want.code, want.span
            ))
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"))
}

#[test]
fn manifest_boundary() {
    let manifest = "[package]\nname = 'sample'\nedition = '2026'";
    let src = "answer := 42\n@export { answer }";
    let m = compile_with_manifest(manifest, "rules/event.styio", src).unwrap();
    assert_eq!(m.module, "sample/rules/event");
    for bad in [
        "../event.styio",
        "/event.styio",
        "rules//event.styio",
        "event.txt",
    ] {
        assert!(compile_with_manifest(manifest, bad, src).is_err())
    }
    assert_eq!(
        compile_with_manifest(&manifest.replace("2026", "2030"), "event.styio", src)
            .unwrap_err()
            .code,
        "edition"
    );
    assert_eq!(
        compile_with_manifest(&format!("{manifest}\nother = 1"), "event.styio", src)
            .unwrap_err()
            .code,
        "manifest"
    );
}

#[test]
fn portable_integer_profile_and_digest() {
    let m = compile("sample/test", "n := 9007199254740991\n@export { n }").unwrap();
    assert_eq!(m.safe_integer_bytes().unwrap(), m.canonical_bytes());
    let m = compile("sample/test", "n := -9007199254740992\n@export { n }").unwrap();
    assert_eq!(m.safe_integer_bytes().unwrap_err().code, "unsafe-integer");
    let m = compile("sample/empty", "@export {}").unwrap();
    let expected = include_bytes!("fixtures/positive/empty.ir.json");
    assert_eq!(&m.canonical_bytes(), expected);
    let hex: String = m
        .digest_sha256()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        hex,
        "080d5b9760db1636ad1c1df03b1f68765d2f9b09c94b547b6aae1f1d08f7ca54"
    );
}

#[test]
fn bounded_source_and_dependency_depth() {
    let within_limit = format!("# f := (b: bool) => {}b\n@export {{ f }}", "!".repeat(32));
    assert!(compile("sample/depth", &within_limit).is_ok());
    for expr in [
        format!("{}1{}", "(".repeat(5000), ")".repeat(5000)),
        std::iter::repeat_n("1", 5000).collect::<Vec<_>>().join("+"),
    ] {
        let src = format!("x := {expr}\n@export {{ x }}");
        assert_eq!(compile("sample/depth", &src).unwrap_err().code, "depth")
    }
    let mut src = String::new();
    for i in 0..120 {
        src.push_str(&format!("x{i:03} := x{:03}\n", i + 1))
    }
    src.push_str("x120 := 1\n@export { x000 }");
    assert_eq!(compile("sample/depth", &src).unwrap_err().code, "depth");
}

#[test]
fn repeated_structure_is_bounded() {
    let mut src = "x00 := \"1111111111111111\"\n".to_owned();
    for i in 1..32 {
        src.push_str(&format!("x{i:02} := x{p:02} + x{p:02}\n", p = i - 1))
    }
    src.push_str("@export { x31 }");
    assert_eq!(compile("sample/expansion", &src).unwrap_err().code, "size");
}

#[test]
fn rule_dependencies_survive_folding_only_when_referenced() {
    let src = r#"
# valid := (n: i64) => n > 0
__ : Row := { Item(n: i64 ?(valid(n))) }
# hidden := (x: i64) => x + 1
r: Row := Item(n: hidden(4))
@export { Row, r }
"#;
    let m = compile("sample/graph", src).unwrap();
    assert_eq!(m.callables.len(), 1);
    assert!(m.callables["sample/graph.valid"][0].private);
    assert_eq!(
        m.values["sample/graph.r"].value["sample/graph.Row.Item"]["n"],
        5
    );
}

#[test]
fn static_types_and_qualified_tags_do_not_depend_on_source_order() {
    let src = "# compare := (a: rank, b: rank) => a < b\n__ : rank := { Z, A }\nx := compare(rank.Z, rank.A)\n@export { x }";
    assert_eq!(
        compile("sample/order", src).unwrap().values["sample/order.x"].value,
        true
    );
}

#[test]
fn literal_choices_require_one_supported_base_type_in_any_order() {
    for choices in [
        "1, true",
        "true, 1",
        "1, \"x\"",
        "\"x\", 1",
        "\"x\", false",
        "false, \"x\"",
        "true, false",
    ] {
        let src = format!("# f := (x: {{{choices}}}) => x\n@export {{ f }}");
        assert_eq!(compile("sample/choices", &src).unwrap_err().code, "shape");
    }

    for choices in ["-1, 1", "1, -1", "\"x\", \"y\"", "\"y\", \"x\""] {
        let src = format!("# f := (x: {{{choices}}}) => x\n@export {{ f }}");
        assert!(compile("sample/choices", &src).is_ok(), "{choices}");
    }
}

#[test]
fn file_entry_resolves_manifest_identity() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let m = styio_config::compile_file(root.join("positive/context_rules.styio")).unwrap();
    assert_eq!(m.module, "sample/positive/context_rules");
}
