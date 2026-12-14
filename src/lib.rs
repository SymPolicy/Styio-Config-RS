//! Compile an in-memory Styio module using the module identity supplied by its host.
//!
//! ```
//! let ir = styio_config::compile("sample/settings", "limit: i64 := 6 * 7\n@export { limit }")?;
//! assert_eq!(ir.values["sample/settings.limit"].value, 42);
//! # Ok::<(), styio_config::Diagnostic>(())
//! ```
#![forbid(unsafe_code)]

mod check;
mod coverage;
mod eval;
pub mod ir;
mod lexer;
mod limits;
mod manifest;
mod parser;
mod reachable;
#[cfg(feature = "eval")]
pub mod reload;
#[cfg(feature = "eval")]
pub mod runtime;
mod scalar;

pub use ir::Module;
use limits::DEPTH;
pub use limits::MAX_BYTES;
pub use manifest::{compile_file, compile_with_manifest};
use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub start: usize,
    pub end: usize,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    #[serde(default, skip_serializing_if = "<[Diagnostic]>::is_empty")]
    pub additional: Box<[Diagnostic]>,
    pub code: String,
    pub message: String,
    pub span: Span,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
}

impl Diagnostic {
    fn in_file(mut self, file: impl Into<PathBuf>) -> Self {
        self.file = Some(file.into());
        for err in &mut self.additional {
            err.file.clone_from(&self.file);
        }
        self
    }
    pub fn primaries(&self) -> impl Iterator<Item = &Diagnostic> {
        std::iter::once(self).chain(self.additional.iter())
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}: {}: {}",
            self.span.line, self.span.column, self.code, self.message
        )
    }
}
impl std::error::Error for Diagnostic {}

type Result<T> = std::result::Result<T, Diagnostic>;
fn diagnostics(mut errors: Vec<Diagnostic>) -> Result<()> {
    errors.sort_by_key(|e| e.span.start);
    errors.dedup_by(|a, b| a.span == b.span && a.code == b.code);
    let mut errors = errors.into_iter();
    if let Some(mut first) = errors.next() {
        first.additional = errors.collect();
        return Err(first);
    }
    Ok(())
}
impl Span {
    fn error(self, code: &str, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            additional: Box::default(),
            code: code.to_owned(),
            message: message.into(),
            span: self,
            file: None,
        }
    }
}

const ORIGIN: Span = Span {
    start: 0,
    end: 0,
    line: 1,
    column: 1,
};

pub(crate) fn depth(n: usize, at: Span) -> Result<()> {
    if n > DEPTH {
        Err(at.error("depth", "nesting or dependency depth exceeded"))
    } else {
        Ok(())
    }
}

fn valid_package_name(pkg: &str) -> bool {
    pkg.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && pkg.len() <= limits::MAX_PACKAGE_BYTES
        && pkg
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_-".contains(&c))
}

/// Compile without consulting the filesystem, process environment or a runtime.
/// `module` is the package-qualified, extensionless identity from the host manifest.
pub fn compile(module: &str, source: &str) -> Result<Module> {
    check_input(module, source)?;
    let ast = parser::parse(source)?;
    if let Some(at) = ast.imports.values().next() {
        return Err(at.error("import", "use compile_file or compile_package for imports"));
    }
    check::compile(module, &ast, &[])
}

fn check_input(module: &str, source: &str) -> Result<()> {
    let mut segments = module.split('/');
    let pkg = segments.next().unwrap_or("");
    if !valid_package_name(pkg)
        || module.len() > limits::MAX_MODULE_BYTES
        || !module.contains('/')
        || !segments.all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        })
    {
        return Err(ORIGIN.error("module-id", "expected a package-qualified module id"));
    }
    if source.len() > MAX_BYTES {
        return Err(ORIGIN.error("size", "source exceeds input limit"));
    }
    Ok(())
}

/// Compile a package using only extensionless module identifiers and UTF-8 sources.
pub fn compile_package(
    entry: &str,
    sources: &std::collections::BTreeMap<String, String>,
) -> Result<Module> {
    manifest::load(entry, |name| {
        let file = format!("{}.styio", name.split_once('/').unwrap().1);
        match sources.get(name) {
            Some(source) => Ok((file, source.clone())),
            None => Err(ORIGIN.error("import", "missing module").in_file(file)),
        }
    })
}
