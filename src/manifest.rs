use crate::{MAX_BYTES, Module, ORIGIN, Result, Span, compile, valid_package_name};
use serde::Deserialize;
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

const MANIFEST_FILE: &str = "styio.toml";

fn source_stem(path: &str) -> Result<&str> {
    path.strip_suffix(".styio")
        .or_else(|| path.strip_suffix(".io"))
        .ok_or_else(|| {
            ORIGIN
                .error("module-id", "expected package-relative .styio or .io path")
                .in_file(path)
        })
}

fn present(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ORIGIN.error("io", "cannot inspect module path")),
    }
}

fn import_path(root: &Path, stem: &str, absent: &mut Vec<PathBuf>) -> Result<String> {
    let mut dir = root.to_owned();
    if let Some((parent, _)) = stem.rsplit_once('/') {
        for part in parent.split('/') {
            dir.push(part);
            if dir.canonicalize().ok().as_ref() != Some(&dir) {
                return Err(ORIGIN.error("io", "missing or indirect import directory"));
            }
            if present(&dir.join(MANIFEST_FILE))? {
                return Err(ORIGIN.error("import", "nested package boundary"));
            }
        }
    }
    let long = format!("{stem}.styio");
    let short = format!("{stem}.io");
    let (selected, other) = match (present(&root.join(&long))?, present(&root.join(&short))?) {
        (true, false) => (long, short),
        (false, true) => (short, long),
        (false, false) => return Err(ORIGIN.error("io", "missing module")),
        (true, true) => {
            return Err(ORIGIN.error(
                "import-ambiguous",
                "both .styio and .io exist for the imported module",
            ));
        }
    };
    let file = root.join(&selected);
    if !file.is_file() || file.canonicalize().ok().as_ref() != Some(&file) {
        return Err(ORIGIN.error("io", "expected a direct, regular module file"));
    }
    absent.push(root.join(other));
    Ok(selected)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    package: Package,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Package {
    name: String,
    edition: toml::Spanned<toml::Value>,
}

fn parse_package(manifest: &str) -> Result<Package> {
    if manifest.len() > crate::limits::MAX_MANIFEST_BYTES {
        return Err(ORIGIN.error("manifest", "manifest too large"));
    }
    let m: Manifest = toml::from_str(manifest)
        .map_err(|_| ORIGIN.error("manifest", "expected [package] with only name and edition"))?;
    let edition = &m.package.edition;
    if edition.get_ref().as_str() != Some("2026") {
        let range = edition.span();
        let prefix = &manifest[..range.start];
        let at = Span {
            start: range.start,
            end: range.end,
            line: prefix.bytes().filter(|&b| b == b'\n').count() + 1,
            column: prefix
                .rsplit('\n')
                .next()
                .unwrap_or_default()
                .chars()
                .count()
                + 1,
        };
        return Err(if edition.get_ref().is_str() {
            at.error("edition", "unsupported package edition")
        } else {
            at.error("manifest", "expected a string edition")
        });
    }
    if m.package.name.contains('/') {
        return Err(ORIGIN.error("manifest", "invalid package name"));
    }
    if !valid_package_name(&m.package.name) {
        return Err(ORIGIN.error("module-id", "expected a package-qualified module id"));
    }
    Ok(m.package)
}

/// Compile explicit inputs without filesystem access. `path` is package-relative.
pub fn compile_with_manifest(manifest: &str, path: &str, source: &str) -> Result<Module> {
    let package = parse_package(manifest).map_err(|e| e.in_file(MANIFEST_FILE))?;
    let stem = source_stem(path)?;
    compile(&format!("{}/{stem}", package.name), source).map_err(|e| e.in_file(path))
}

fn read(
    path: &Path,
    limit: usize,
    inputs: &mut Vec<(std::path::PathBuf, std::fs::Metadata)>,
) -> Result<String> {
    let file = File::open(path).map_err(|_| ORIGIN.error("io", "cannot open input"))?;
    let meta = file
        .metadata()
        .map_err(|_| ORIGIN.error("io", "cannot inspect input"))?;
    if !meta.is_file() {
        return Err(ORIGIN.error("io", "input must be a regular file"));
    }
    inputs.push((path.to_owned(), meta));
    let mut s = String::new();
    file.take(limit as u64 + 1)
        .read_to_string(&mut s)
        .map_err(|_| ORIGIN.error("io", "cannot read UTF-8 input"))?;
    if s.len() > limit {
        return Err(ORIGIN.error("size", "input exceeds size limit"));
    }
    Ok(s)
}

fn unchanged(path: &Path, old: &std::fs::Metadata) -> bool {
    let Ok(new) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (old.dev(), old.ino(), old.ctime(), old.ctime_nsec())
            != (new.dev(), new.ino(), new.ctime(), new.ctime_nsec())
        {
            return false;
        }
    }
    old.len() == new.len() && old.modified().ok() == new.modified().ok()
}

/// Opt-in input discovery. The evaluator itself never opens files or resolves resources.
pub fn compile_file(entry: impl AsRef<Path>) -> Result<Module> {
    let entry = entry.as_ref();
    let entry = entry
        .canonicalize()
        .map_err(|_| ORIGIN.error("io", "cannot locate module").in_file(entry))?;
    for root in entry.ancestors().skip(1) {
        let path = root.join(MANIFEST_FILE);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() => (),
            Ok(_) => {
                return Err(ORIGIN
                    .error("manifest", "manifest must be a regular file")
                    .in_file(MANIFEST_FILE));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(ORIGIN
                    .error("io", "cannot inspect manifest")
                    .in_file(MANIFEST_FILE));
            }
        }
        let relative = entry.strip_prefix(root).unwrap();
        if !entry.is_file() {
            return Err(ORIGIN
                .error("io", "module must be a regular file")
                .in_file(relative));
        }
        let mut inputs = Vec::new();
        let manifest = read(&path, crate::limits::MAX_MANIFEST_BYTES, &mut inputs)
            .map_err(|e| e.in_file(MANIFEST_FILE))?;
        let path = relative
            .to_str()
            .ok_or_else(|| {
                ORIGIN
                    .error("module-id", "expected UTF-8 module path")
                    .in_file(relative)
            })?
            .replace(std::path::MAIN_SEPARATOR, "/");
        let pkg = parse_package(&manifest).map_err(|e| e.in_file(MANIFEST_FILE))?;
        let id = format!("{}/{}", pkg.name, source_stem(&path)?);
        let mut absent = Vec::new();
        let candidate = load(&id, |name| {
            let file = if name == id {
                path.clone()
            } else {
                import_path(root, name.split_once('/').unwrap().1, &mut absent)?
            };
            let source =
                read(&root.join(&file), MAX_BYTES, &mut inputs).map_err(|e| e.in_file(&file))?;
            Ok((file, source))
        })
        .map_err(|e| {
            if e.file.is_none() {
                e.in_file(relative)
            } else {
                e
            }
        })?;
        // An import also depends on the other spelling remaining absent.
        if !inputs.iter().all(|(p, m)| unchanged(p, m))
            || absent.iter().any(|p| !matches!(present(p), Ok(false)))
        {
            return Err(ORIGIN.error("changed", "input changed during compilation"));
        }
        return Ok(candidate);
    }
    Err(ORIGIN.error("manifest", "no enclosing styio.toml"))
}

use std::collections::{BTreeMap, BTreeSet};
pub(crate) struct Loaded {
    pub module: Module,
    pub exports: BTreeSet<String>,
}
pub(crate) fn load(
    entry: &str,
    mut read: impl FnMut(&str) -> Result<(String, String)>,
) -> Result<Module> {
    fn visit(
        id: &str,
        files: &mut BTreeMap<String, Loaded>,
        busy: &mut BTreeSet<String>,
        left: &mut usize,
        read: &mut impl FnMut(&str) -> Result<(String, String)>,
    ) -> Result<()> {
        if files.contains_key(id) {
            return Ok(());
        }
        crate::depth(busy.len(), ORIGIN)?;
        crate::check_input(id, "")?;
        let (pkg, _) = id.split_once('/').unwrap();
        if !busy.insert(id.into()) {
            return Err(ORIGIN.error("import-cycle", "cyclic module import"));
        }
        let (file, source) = read(id)?;
        *left = left.checked_sub(source.len()).ok_or_else(|| {
            ORIGIN
                .error("size", "package input exceeds budget")
                .in_file(&file)
        })?;
        let ast = crate::parser::parse(&source).map_err(|e| e.in_file(&file))?;
        for (name, at) in &ast.imports {
            if name.split_once('/').map(|p| p.0) != Some(pkg) {
                return Err(at
                    .error("import", "expected a package-local module")
                    .in_file(&file));
            }
            visit(name, files, busy, left, read).map_err(|mut e| {
                if e.file.is_none() {
                    e.span = *at;
                    e = e.in_file(&file);
                }
                e
            })?;
        }
        let imports = ast.imports.keys().map(|n| &files[n]).collect::<Vec<_>>();
        let module = crate::check::compile(id, &ast, &imports).map_err(|e| e.in_file(&file))?;
        files.insert(
            id.into(),
            Loaded {
                module,
                exports: ast.exports.into_keys().collect(),
            },
        );
        busy.remove(id);
        Ok(())
    }
    let mut files = BTreeMap::new();
    let mut left = MAX_BYTES;
    visit(
        entry,
        &mut files,
        &mut BTreeSet::new(),
        &mut left,
        &mut read,
    )?;
    Ok(files.remove(entry).unwrap().module)
}
