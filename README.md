# Styio-Config-RS

`styio-config` is a Rust library that reads Styio configuration modules in
process and returns their canonical JSON IR.

A configuration file is an ordinary Styio module that contains only
declarations: named records, sum types, final bindings, rules written as
match-bodied callables, and an `@export` list. The library parses that
subset, checks it, evaluates the exported data at compile time, and emits the
same IR bytes as `styio --emit-ir`.

## Status

Nothing is implemented yet. The language contract lives in the Styio
repository under `docs/design/syntax/features/`, starting from
`docs/design/syntax/DATA-SHAPE-DECISIONS-2026-11-28.md`. The shared
conformance corpus will live in `tests/conformance/config/` there, and this
library must pass all of it before its first release.

## License

Apache License 2.0. See [LICENSE](LICENSE).
