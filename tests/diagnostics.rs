use serde::Deserialize;
use std::{
    fs,
    path::{Path, PathBuf},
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
    let case = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/invalid-edition");
    let entry = case.join("entry.styio");
    let error = styio_config::compile_file(&entry).unwrap_err();
    let expected: Vec<PrimaryDiagnostic> = serde_json::from_slice(include_bytes!(
        "fixtures/invalid-edition/expected.diagnostics.json"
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
