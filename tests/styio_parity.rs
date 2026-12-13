use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct PrimaryDiagnostic {
    code: String,
    file: PathBuf,
    line: usize,
    column: usize,
}

fn primary_diagnostic(
    error: styio_config::Diagnostic,
    case: &Path,
    entry: &Path,
) -> PrimaryDiagnostic {
    // File-less diagnostics have no more specific location than the requested entry.
    let file = error.file.as_deref().unwrap_or(entry);
    PrimaryDiagnostic {
        code: error.code,
        file: file.strip_prefix(case).unwrap_or(file).to_owned(),
        line: error.span.line,
        column: error.span.column,
    }
}

#[test]
fn invalid_edition_matches_manifest_golden() {
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/parity/invalid-edition");
    let entry = case.join("entry.styio");
    let error = styio_config::compile_file(&entry).unwrap_err();
    let expected: Vec<PrimaryDiagnostic> = serde_json::from_slice(include_bytes!(
        "fixtures/parity/invalid-edition/expected.diagnostics.json"
    ))
    .unwrap();
    assert_eq!(
        [primary_diagnostic(error, &case, &entry)].as_slice(),
        expected
    );
}

#[test]
fn named_and_fileless_source_errors_preserve_their_span() {
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let entry = case.join("negative/utf8_span.styio");
    let source = fs::read_to_string(&entry).unwrap();
    let located = styio_config::compile_file(&entry).unwrap_err();
    let fileless = styio_config::compile("sample/test", &source).unwrap_err();
    assert_eq!(
        located.file.as_deref(),
        Some(Path::new("negative/utf8_span.styio"))
    );
    assert!(fileless.file.is_none());
    let expected = PrimaryDiagnostic {
        code: "type".into(),
        file: "negative/utf8_span.styio".into(),
        line: 1,
        column: 12,
    };
    for error in [located, fileless] {
        assert_eq!(primary_diagnostic(error, &case, &entry), expected);
    }
}

#[test]
#[ignore = "requires a pinned corpus and C++ compiler; use scripts/verify-parity.sh"]
fn pinned_styio_corpus() {
    let root = PathBuf::from(std::env::var_os("STYIO_PARITY_CORPUS").expect("set corpus path"));
    let compiler =
        PathBuf::from(std::env::var_os("STYIO_PARITY_COMPILER").expect("set compiler driver"));
    let mut cases: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| entry.file_type().unwrap().is_dir())
        .map(|entry| entry.path())
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "the pinned Styio corpus is empty");
    let (mut positive, mut negative) = (0, 0);
    for case in cases {
        let name = case.display();
        assert!(
            case.join("styio.toml").is_file(),
            "{name}: missing manifest"
        );
        let files: Vec<_> = fs::read_dir(&case)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.is_file()
                    && path
                        .extension()
                        .is_some_and(|ext| ext == "styio" || ext == "io")
            })
            .collect();
        let entry = match files.as_slice() {
            [only] => only.clone(),
            _ => {
                let mut entries = files
                    .iter()
                    .filter(|p| p.file_stem().is_some_and(|s| s == "entry"));
                let entry = entries.next().expect("missing corpus entry");
                assert!(entries.next().is_none(), "{name}: ambiguous corpus entry");
                entry.clone()
            }
        };
        assert!(entry.is_file(), "{name}: missing corpus entry");

        let ir = case.join("expected.ir.json");
        let diagnostics = case.join("expected.diagnostics.json");
        assert_ne!(
            ir.is_file(),
            diagnostics.is_file(),
            "{name}: need exactly one golden"
        );
        let rust = styio_config::compile_file(&entry);
        let relative = entry.strip_prefix(&case).unwrap();
        let cpp = Command::new(&compiler)
            .current_dir(&case)
            .arg(relative)
            .output()
            .unwrap_or_else(|error| panic!("{name}: failed to execute compiler driver: {error}"));
        if ir.is_file() {
            let expected = fs::read(ir).unwrap();
            let rust = rust.unwrap_or_else(|error| panic!("{name}: Rust failed: {error}"));
            assert_eq!(rust.canonical_bytes(), expected, "{name}: Rust IR bytes");
            assert!(cpp.status.success(), "{name}: C++ failed: {:?}", cpp.status);
            assert_eq!(cpp.stdout, expected, "{name}: C++ IR bytes");
            positive += 1;
        } else {
            let expected: Vec<PrimaryDiagnostic> =
                serde_json::from_slice(&fs::read(diagnostics).unwrap()).unwrap();
            assert!(!expected.is_empty(), "{name}: empty diagnostic golden");
            let error = rust.expect_err(&format!("{name}: Rust unexpectedly compiled"));
            let rust = error
                .primaries()
                .map(|e| primary_diagnostic(e.clone(), &case, &entry))
                .collect::<Vec<_>>();
            assert_eq!(rust.as_slice(), expected, "{name}: Rust diagnostics");
            assert_eq!(
                cpp.status.code(),
                Some(1),
                "{name}: C++ did not report a diagnostic"
            );
            let actual: Vec<PrimaryDiagnostic> = serde_json::from_slice(&cpp.stderr)
                .unwrap_or_else(|error| panic!("{name}: invalid C++ diagnostic protocol: {error}"));
            assert_eq!(actual, expected, "{name}: C++ diagnostics");
            negative += 1;
        }
    }
    assert!(
        positive > 0 && negative > 0,
        "need positive and negative cases"
    );
    println!("Matched {positive} IR cases and {negative} diagnostic cases in both implementations");
}
