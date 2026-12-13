use std::{
    fs,
    path::{Path, PathBuf},
};
use styio_config::{compile_file, compile_with_manifest};

const MANIFEST: &str = "[package]\nname='demo'\nedition='2026'\n";
const ENTRY: &str = "@import { demo/lib }\nx := y + 1\n@export { x }";
const LIB: &str = "y := 41\n@export { y }";

struct Package(PathBuf);
impl Package {
    fn new(case: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("styio-extensions-{case}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let package = Self(root);
        package.write("styio.toml", MANIFEST);
        package
    }
    fn write(&self, file: &str, src: impl AsRef<[u8]>) {
        fs::write(self.0.join(file), src).unwrap();
    }
    fn error(&self, entry: &str, code: &str, file: &str, src: &str, token: &str) {
        let e = compile_file(self.0.join(entry)).unwrap_err();
        assert_eq!(e.primaries().count(), 1);
        assert_eq!(e.code, code);
        assert_eq!(e.file.as_deref(), Some(Path::new(file)));
        let start = src.find(token).unwrap();
        assert_eq!((e.span.start, e.span.end), (start, start + token.len()));
        let prefix = &src[..start];
        assert_eq!(e.span.line, prefix.matches('\n').count() + 1);
        assert_eq!(
            e.span.column,
            prefix.rsplit('\n').next().unwrap().chars().count() + 1
        );
    }
}
impl Drop for Package {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn explicit_paths_select_the_requested_source() {
    let p = Package::new("explicit");
    p.write("entry.io", LIB);
    let io = compile_file(p.0.join("entry.io")).unwrap();
    assert_eq!(io.module, "demo/entry");
    assert_eq!(
        compile_file(p.0.join("entry.styio")).unwrap_err().code,
        "io"
    );
    p.write("entry.styio", LIB);
    for path in ["entry.io", "entry.styio"] {
        assert_eq!(
            compile_file(p.0.join(path)).unwrap().canonical_bytes(),
            io.canonical_bytes()
        );
        assert_eq!(
            compile_with_manifest(MANIFEST, path, LIB)
                .unwrap()
                .canonical_bytes(),
            io.canonical_bytes()
        );
    }
    p.write("entry.styio", "y := 7\n@export { y }");
    for (file, n) in [("entry.io", 41), ("entry.styio", 7)] {
        assert_eq!(
            compile_file(p.0.join(file)).unwrap().values["demo/entry.y"].value,
            n
        );
    }
    let bad = "y:bool := 1\n@export { y }";
    p.write("entry.io", bad);
    p.error("entry.io", "type", "entry.io", bad, "1");
    for invalid in [
        "entry.IO",
        "entry.txt",
        "entry.io.styio",
        "../entry.io",
        "entry",
    ] {
        assert_eq!(
            compile_with_manifest(MANIFEST, invalid, LIB)
                .unwrap_err()
                .code,
            "module-id"
        );
    }
}

#[test]
fn changing_suffixes_keeps_imported_rules_and_nominal_types_identical() {
    let p = Package::new("rename");
    fs::create_dir(p.0.join("sub")).unwrap();
    p.write(
        "entry.styio",
        "@import { demo/sub/lib }\n# get(r:Row) => read(r)\n@export {get}",
    );
    p.write(
        "sub/lib.io",
        "__ : Row := (n:i64)\n# read(r:Row) => r.n\n@export {Row,read}",
    );
    let m = compile_file(p.0.join("entry.styio")).unwrap();
    assert!(m.types.contains_key("demo/sub/lib.Row"));
    assert!(m.callables.contains_key("demo/sub/lib.read"));
    fs::rename(p.0.join("entry.styio"), p.0.join("entry.io")).unwrap();
    fs::rename(p.0.join("sub/lib.io"), p.0.join("sub/lib.styio")).unwrap();
    assert_eq!(
        compile_file(p.0.join("entry.io"))
            .unwrap()
            .canonical_bytes(),
        m.canonical_bytes()
    );
    #[cfg(feature = "eval")]
    {
        let prepared = styio_config::runtime::prepare_bytes(&m.canonical_bytes()).unwrap();
        assert_eq!(
            prepared
                .evaluate("get", &[serde_json::json!({"n":42})], Default::default())
                .unwrap(),
            42
        );
    }
}

#[test]
fn forwarding_a_value_preserves_the_defining_type_without_importing_its_name() {
    let p = Package::new("nominal");
    p.write("a.io", "__ : R := (n: i64)\n@export { R }");
    p.write(
        "b.styio",
        "@import { demo/a }\ny: R := (n: 3)\n@export { y }",
    );
    for (decl, extra) in [
        ("", ""),
        ("__ : R := (x: string)\n", ", R"),
        ("__ : R := (n: i64)\n", ""),
        ("R := 0\n", ", R"),
        ("__ : Other := (x: string)\n", ", Other"),
    ] {
        let src = format!("@import {{ demo/b }}\n{decl}z := y\n@export {{ z{extra} }}");
        p.write("entry.io", src);
        let m = compile_file(p.0.join("entry.io")).unwrap();
        let bytes = m.canonical_bytes();
        let doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            doc["values"]["demo/entry.z"],
            serde_json::json!({"type":"demo/a.R","value":{"n":3}})
        );
        assert_eq!(
            doc["types"]["demo/a.R"]["record"]["fields"],
            serde_json::json!([{"name":"n","type":"i64"}])
        );
        assert!(!m.values.contains_key("demo/b.y"));
        if decl.contains("R := (x:") {
            assert_eq!(
                doc["types"]["demo/entry.R"]["record"]["fields"],
                serde_json::json!([{"name":"x","type":"string"}])
            );
        }
        #[cfg(feature = "eval")]
        {
            styio_config::runtime::validate(&m).unwrap();
            styio_config::runtime::prepare_bytes(&bytes).unwrap();
        }
    }
    p.write("entry.io", "@import { demo/b }\nz := y\n@export { z }");
    p.write(
        "next.styio",
        "@import { demo/entry }\nrows := [z]\nanswer := z.n\n@export { rows, answer }",
    );
    let m = compile_file(p.0.join("next.styio")).unwrap();
    assert_eq!(m.values["demo/next.answer"].value, 3);
    assert!(m.types.contains_key("demo/a.R"));
    for (body, code) in [
        ("__ : R := (n: i64)\nz: R := y\n@export { z, R }", "type"),
        ("@export { y }", "export"),
    ] {
        p.write("entry.io", format!("@import {{ demo/b }}\n{body}"));
        assert_eq!(compile_file(p.0.join("entry.io")).unwrap_err().code, code);
    }
}

#[test]
fn hidden_binding_types_point_to_the_annotation_in_the_actual_file() {
    let p = Package::new("hidden");
    let b = "@import { demo/a }\ny: R := (n: 3)\n@export { y }";
    let entry = "@import { demo/b }\nz: R := (n: 3)\n@export { z }";
    p.write("a.io", "__ : R := (n: i64)\n@export { R }");
    p.write("b.styio", b);
    p.write("entry.io", entry);
    p.error("entry.io", "type", "entry.io", entry, "R");
    p.write("a.io", "__ : R := (n: i64)\ntoken := 1\n@export { token }");
    p.error("entry.io", "type", "b.styio", b, "R");
}

#[test]
fn forwarded_sum_values_do_not_import_constructors_or_sibling_exports() {
    let p = Package::new("tags");
    p.write(
        "a.io",
        "__ : S := { Idle, Data(n:i64) }\nother := 9\n@export { S, other }",
    );
    p.write(
        "b.styio",
        "@import { demo/a }\ny:S := Data(3)\n@export { y }",
    );
    p.write("entry.io", "@import { demo/b }\nz := y\n@export { z }");
    let m = compile_file(p.0.join("entry.io")).unwrap();
    assert_eq!(
        m.values["demo/entry.z"].value,
        serde_json::json!({"demo/a.S.Data":{"n":3}})
    );
    assert_eq!(m.values.len(), 1);
    for expr in ["Idle", "Data(4)", "other"] {
        let src = format!("@import {{ demo/b }}\nz := {expr}\n@export {{ z }}");
        p.write("entry.io", src);
        assert_eq!(
            compile_file(p.0.join("entry.io")).unwrap_err().code,
            "name",
            "{expr}"
        );
    }
}

#[test]
fn reachable_private_types_cannot_be_published_through_a_namesake() {
    let p = Package::new("private");
    p.write(
        "a.io",
        "__ : R := (n:i64)\n# make:R := () => (n:3)\n@export { make }",
    );
    p.write(
        "b.styio",
        "@import { demo/a }\n# get() => make()\n@export { get }",
    );
    for local in ["__ : R := (x:string)", "R := 0"] {
        p.write(
            "entry.io",
            format!("@import {{ demo/b }}\n{local}\nz := get()\n@export {{ z, R }}"),
        );
        let e = compile_file(p.0.join("entry.io")).unwrap_err();
        assert_eq!(e.code, "private-type");
        assert_eq!(e.file.as_deref(), Some(Path::new("entry.io")));
        assert_eq!((e.span.line, e.span.column), (4, 11));
    }
    p.write("a.io", "__ : R := (n:i64)\ny:R := (n:3)\n@export { y }");
    let e = compile_file(p.0.join("entry.io")).unwrap_err();
    assert_eq!(e.code, "private-type");
    assert_eq!(e.file.as_deref(), Some(Path::new("a.io")));
}

#[test]
fn unclosed_strings_point_at_the_opening_quote_in_entries_and_dependencies() {
    for lib in ["lib.io", "lib.styio"] {
        let p = Package::new(lib);
        p.write("entry.io", ENTRY);
        for ending in ["", "\n", "\r\n"] {
            let src = format!("base := \"unfinished{ending}");
            p.write(lib, &src);
            p.error(lib, "syntax", lib, &src, "\"");
            p.error("entry.io", "syntax", lib, &src, "\"");
        }
    }
}

#[test]
fn import_errors_belong_to_the_edge_or_actual_source() {
    let p = Package::new("errors");
    p.write("entry.io", ENTRY);
    p.error("entry.io", "io", "entry.io", ENTRY, "demo/lib");
    p.write("lib.io", LIB);
    p.write("lib.styio", LIB);
    p.error(
        "entry.io",
        "import-ambiguous",
        "entry.io",
        ENTRY,
        "demo/lib",
    );
    fs::remove_file(p.0.join("lib.styio")).unwrap();
    let bad = "y:bool := 42\n@export {y}";
    p.write("lib.io", bad);
    p.error("entry.io", "type", "lib.io", bad, "42");
    for (src, code, token) in [
        ("base := \"\\q\"", "lex", "\""),
        ("y : := 2\n@export {y}", "syntax", ":="),
    ] {
        p.write("lib.io", src);
        p.error("entry.io", code, "lib.io", src, token);
    }
    p.write("lib.io", [0xff]);
    p.error("entry.io", "io", "lib.io", "", "");
    let back = "\n@import { demo/entry }\n@export {}";
    p.write("lib.io", "@import { demo/back }\n@export {}");
    p.write("back.styio", back);
    p.error("entry.io", "import-cycle", "back.styio", back, "demo/entry");
    let mixed = "// 例\n@import { demo/missing-name }\n@export {}";
    p.write("lib.io", mixed);
    p.error("entry.io", "io", "lib.io", mixed, "demo/missing-name");
    for (name, code) in [("other/lib", "import"), ("demo/sub/lib", "import")] {
        let src = format!("@import {{ {name} }}\n@export {{}}");
        p.write("entry.io", &src);
        if name.starts_with("demo/") {
            fs::create_dir(p.0.join("sub")).unwrap();
            p.write("sub/styio.toml", MANIFEST);
            p.write("sub/lib.io", LIB);
        }
        p.error("entry.io", code, "entry.io", &src, name);
    }
}

#[cfg(unix)]
#[test]
fn indirect_files_and_directories_cannot_escape_the_package() {
    use std::os::unix::fs::symlink;
    let p = Package::new("indirect");
    let outside = Package::new("outside");
    outside.write("lib.io", LIB);
    p.write("entry.styio", ENTRY);
    symlink(outside.0.join("lib.io"), p.0.join("lib.io")).unwrap();
    p.error("entry.styio", "io", "entry.styio", ENTRY, "demo/lib");
    symlink(&outside.0, p.0.join("dir")).unwrap();
    let src = "@import { demo/dir/lib }\n@export {}";
    p.write("entry.styio", src);
    p.error("entry.styio", "io", "entry.styio", src, "demo/dir/lib");
}
