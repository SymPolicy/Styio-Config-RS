# styio-config

Compile declarative [Styio](https://github.com/SymPolicy/Styio) modules in Rust.
Styio is a general-purpose language for interaction with directed dataflow.
This crate implements a declaration-only subset of that language, not a second
configuration syntax. It returns typed IR and canonical JSON without invoking a
compiler process. No runtime, placeholders or network connection are needed.

```styio
__ : Event := { Opened, Changed(path: string) }
# describe := (event: Event) ?= {
  Opened => "started"
  Changed(path: p) => p
}
example := describe(Event.Changed("notes.txt"))
@export { Event, describe, example }
```

## In process

```rust
use styio_config::{compile, Diagnostic};

fn main() -> Result<(), Diagnostic> {
    let module = compile("sample/settings", "limit: u16 := 2 * 21\n@export { limit }")?;
    assert_eq!(module.values["sample/settings.limit"].value, 42);
    let bytes = module.canonical_bytes();
    let digest: [u8; 32] = module.digest_sha256();
    Ok(())
}
```

- `compile(module_id, source)` takes the package-qualified identity and UTF-8
  source explicitly. `compile_with_manifest(manifest, relative_path, source)`
  derives the identity from `[package] name`, `edition = "2026"` and the
  package-relative `.styio` or `.io` path. The suffix is not part of the
  module ID. Both are pure in-memory entrypoints.
- `compile_package(entry_id, &sources)` takes an in-memory `BTreeMap` of
  module IDs to sources. `@import { sample/types }` brings exported names into
  scope. Cycles, conflicting names and cross-package imports are errors.
- `compile_file(entry)` reads the exact `.io` or `.styio` file named by the
  caller, even if both exist, and the nearest enclosing `styio.toml`.
  `@import { sample/types }` requires exactly one of `types.io` and
  `types.styio` in package `sample`. Both present is `import-ambiguous`;
  neither present is `io`. Import errors point at the module path in the
  importing file; source errors name the file actually read.
  A local binding initialized from an imported value can be exported under
  its own name. Its nominal type keeps the defining module's identity, even
  when a local type has the same name. This does not import the original
  module's type names, tags or other declarations into scope.
  The loader rejects indirect import paths and changes detected
  during compilation. Use immutable directories and an atomic entry switch when
  several files must be deployed as a single transaction.
- Each returns `Result<ir::Module, Diagnostic>`. A diagnostic has a `code`,
  human-readable `message`, and `span` with half-open UTF-8 byte offsets
  `start`/`end`, one-based `line` and Unicode-scalar `column`. Iterate
  `error.primaries()` for the first and additional independent errors in
  source order. Unrecoverable parse or dependency errors stop that phase.
  When known, `file` identifies the input that owns
  the span: `styio.toml` or the package-relative module path. A failure to
  locate the entry reports the path supplied to `compile_file`. In-memory
  `compile` diagnostics have no `file`.
- Treat environment and policy separately. Policy can declare typed rule
  parameters or name `@env("DEMO_ROOM")` and `@secret("placeholder")`
  references. The compiler never resolves those references, imports process
  variables, reads a clock, or executes an action. The host supplies runtime
  arguments and controls whether and how to resolve a reference.

## Implemented source surface

```styio
queue.concurrency = 4
queue.batch_size = 32
```

`HotReloadStore::<Queue>::load(path, "queue")` reads this group as a single
value. The host chooses constraints such as `NonZeroUsize`; zero is an
ordinary integer in Styio. A rejected reload keeps the previous snapshot.

Each `group.field = expression` sets one field once, in source order.
Fields can read earlier fields, including those in other groups. Simple
helpers such as `workers = 8` are private and must precede their uses. Without `@export`,
only the groups are exported. An explicit export list selects the public
names instead. Modules without groups still require `@export`.
The compiler infers record schemas; `StyioConfig_` names generated for a
group are not source type declarations. Record fields no longer accept
postfix guards. Existing guards in incoming IR are still checked.

In named calls such as `pack(b = 2, a = b)`, both expressions read the
caller’s scope in written order. Neither writes to the caller.

| Construct | Syntax and checks |
|---|---|
| Records | `__ : R := (id: string, limit: u16 := 2, note?: string)`. Nominal and closed; labelled construction in expected-type position, declaration-order encoding, field reads and `r.note \| "none"`. Reject unknown, duplicate or missing fields; no sibling-field dependencies in defaults. |
| Sums | `__ : Choice := { Keep, Replace(text: string) }`. Scoped unit tags and closed payloads; named arguments and single-field positional payloads. IR tags are always qualified. Unit-only sums retain declaration order for comparisons. Inline string/integer literal choices in type position. |
| Data | Final `name [: T] := expr` bindings, including forward references. `bool`, UTF-8 `string`, checked `i8/u8` through `i128/u128`, finite `f32/f64`, `(T, U)` tuples, homogeneous `list[T]`, `dict[string, V]` and `dict { "key": value }`. Empty collections need a type. |
| Composition | `(..base, port: 8443)`, `dict { ..base, "key": value }`, `[x, ..xs, ..ys]`, `$"node-{region}"`, and frozen `#(i64): i64` record fields (named references or closure-free literals). Dictionary entries evaluate in source order after the optional base. Later equal keys replace earlier values without skipping their evaluation. |
| Finite consumers | `xs >> #(x) => { <\| x+x }` maps a list or dictionary to a list. A line-leading `>>` requires its consumer on that line. A rule body can bind one local, as in `{ tmp := x+1` followed by `<\| tmp*2 }`. No sessions or mutable streams. |
| Materialized ranges | `[lo..hi]` produces `list[i64]` with both endpoints, empty if `lo > hi`. Static calls may supply the endpoints. IR v1 has no dynamic range node: a retained rule needs foldable bounds. Step ranges are reserved. |
| Choices | Disjoint `_: T` options, literal options, single-field positional payloads, and declaration-order `max` / `min` for unit sums. Named all-literal sums widen to `string` or `i64`, not vice versa. Integer options must fit `i64`. Nested record, tuple, list, variant and type-test patterns. |
| Checked construction | `duration`, `timestamp`, `time_zone`, `url`, `uuid`, `byte_size`, `regex`, `glob`, `time_window`. Invalid constants fail; runtime `?\| url(raw) \| fallback` recovers only construction or guard failure. Arithmetic alone is not a recovery operation; arithmetic errors in constructor arguments propagate. RE2 escape and class checks use `regex-syntax` for structural validation without matching or changing stored patterns. |
| Expressions | Field access, ordinary calls, arithmetic, comparisons, Boolean operators, string concatenation, lazy `?(cond) => yes \| no`, and expression `?=`. Arithmetic overflow and division by zero fail compilation when evaluated. |
| Rules | `# name [: Result] := (p: T, ...) => expr` or `?= { ... }`; a single parameter-head declaration can also be used. `# answer => 7` is shorthand for `# answer() => 7`, called as `answer()`. Named arguments and trailing defaults. One- and multi-parameter matches: literals, `_`, tag and payload binding patterns, `..` in payload patterns, comma-separated alternatives, and `?(guard)`. An unknown bare tag cannot catch all inputs. All alternatives agree on bindings. Guarded arms do not establish coverage; unreachable arms are rejected. |
| Exports | `@export { name, Type, rule }`. Export the nominal type of an exported data value. Include only listed values, reachable type schemas, and exported/reachable callable bodies. `//!` module and `///` declaration/field text are preserved. |

Parameter-head declarations such as `# render(x: string) => x` may overload
by arity or annotated parameter type. `# render := ...` is unique.
This is not a general Styio interpreter. Mutable state, source annotations, I/O and recursion are not
accepted in this subset. Finals, including private finals, are checked and
evaluated during compilation. Expressions in a callable are statically
checked even when an arm is never selected during constant evaluation.
Arguments, fields and spreads evaluate once in source order. For reordered
labels, an irrefutable match binds inputs before reading the slots in
declaration order. A single unconditional first-use local can be inlined;
other locals retain an explicit binding.

## IR v1

`ir::Module` and the type, shape, callable, pattern and expression types in
`ir` implement Serde. Hosts can inspect them directly or deserialize the same
JSON with `serde_json`. Check `styio_ir == 1` and `edition == "2026"` before
consuming a document. For the Rust example above, the exact bytes are:

```json
{"styio_ir":1,"edition":"2026","module":"sample/settings","types":{},"values":{"sample/settings.limit":{"type":"u16","value":42}},"callables":{}}
```

Keys at the root are `styio_ir`, `edition`, `module`, optional `doc`, `types`,
`values`, `callables`, in that order. The three tables use `<module>.<name>`
keys. Type entries carry `record.fields` or `sum.options`; value entries
carry `type` and `value`. Callable entries are arrays of `{params,result,body}`
members; bodies and patterns use one-key typed expression nodes. Defaulted
arguments are filled, names resolved, and final data references folded.
Variant values use `{"<module>.<Type>.<Tag>":{...}}`, with `{}` for a unit
tag. Optional absent fields are omitted, not written as `null`.

`canonical_bytes()` on a compiler result emits compact UTF-8 without a
trailing newline. Schema keys have fixed order, record fields retain their
declaration order, and dictionaries and name tables use RFC 8785 key ordering
(UTF-16 code units). This is **not** whole-document JCS sorting. Integer
tokens retain their exact decimal values; never decode them through `f64`.
`safe_integer_bytes()` additionally rejects integers outside
`[-9007199254740991, 9007199254740991]` for binary64-only readers.
`digest_sha256()` hashes the exact canonical bytes; the digest is not a field
of the document.

Compilation bounds input, nesting, intermediate materialization, and match
coverage work. Per-module evaluation is limited to 10,000,000 steps and
16 MiB of canonical output. Budget exhaustion is a diagnostic, never a
partial IR.

## Pure rules and reloads

The default `eval` feature exposes `runtime` and `reload`. Set
`default-features = false` for static compilation and IR alone. No policy can
request a host callback or read a named capability.

```rust
use styio_config::{compile, runtime::{Budget, prepare}};

let module = compile("sample/event", "# score(x: i64) => x + 1 @export { score }")?;
let rules = prepare(module)?;
let budget = Budget { steps: 256, depth: 16 };
let score: i64 = rules.evaluate_serde("score", (41,), budget)?;
assert_eq!(score, 42);
# Ok::<(), styio_config::Diagnostic>(())
```

`runtime::validate(&module)` checks a module without preparing it.
`prepare(module)` runs the checks itself and returns an immutable
`PreparedModule`. For external documents use `prepare_bytes(bytes)` directly,
not a generic JSON map: canonical re-encoding rejects extra keys, duplicate
keys and noncanonical bytes before evaluation. `evaluate` accepts JSON values;
`evaluate_typed` takes `ir::ValueEntry` arguments to distinguish overloads
with the same wire representation. Each invocation has private counters.
The depth ceiling is 48; step exhaustion, malformed input and arithmetic
failures return errors, not a default decision. Source spans are in-memory
metadata only; imported IR without spans reports the document origin.

`reload::HotReloadStore::<Config>::load(path, "config")` compiles, prepares
and decodes a named export. Use a Serde struct, not a catch-all map or
flattened fields, for a closed host schema. `load_with_env` selects a path
override by an explicit host variable. Keep `store.snapshot()` for a request:
its `value`, `prepared` rules and `generation` are published together.
Call `reload()` on a file notification, or `reload_generation(n)` with a
monotonic generation greater than the initial 1. Failed loads leave existing
readers and the active snapshot intact. No background watcher runs.

For C or Go hosts build `cargo build --release -p styio-config-ffi`.
The [C header](crates/styio-config-ffi/include/styio_config.h) and
[ownership example](crates/styio-config-ffi/README.md) describe paired handle
and byte-buffer release. The core forbids unsafe Rust and also builds for
`wasm32-unknown-unknown`; supply in-memory sources on that target.

## Verification

Run `scripts/verify.sh` for formatting, Clippy, integration tests, doc tests
and compilation of the packaged crate. With dependencies cached:

```sh
CARGO_NET_OFFLINE=true scripts/verify.sh
cargo package --offline --locked --allow-dirty --list
cargo publish --offline --locked --allow-dirty --dry-run
```

Cargo can require registry access even for a publication dry run. If it
refuses an HTTP request in offline mode, local package verification remains
valid but the registry dry run has not passed.

`tests/fixtures/positive` pairs real `.styio` modules with byte-exact IR.
`tests/fixtures/negative` pairs invalid modules with diagnostic codes and
exact primary spans. `context_rules` illustrates immutable entry selection;
`lifecycle` exports a callable for event dispatch. These are examples, not
built-in domain schemas.

### Cross-implementation checks

The local fixtures test the Rust implementation. To compare canonical IR v1
and primary diagnostics across implementations, run the separate
`pinned_styio_corpus` test through `scripts/verify-parity.sh`. It is ignored
by the default test runs because it needs a corpus and compiler driver.

Use a local Styio checkout and the full commit ID containing the corpus.
Pass an executable driver for the C++ compiler built from that same commit.
Both paths must be absolute.

```sh
CARGO_NET_OFFLINE=true sh scripts/verify-parity.sh \
  /absolute/path/to/Styio FULL_STYIO_COMMIT /absolute/path/to/compiler-driver
```

The runner extracts only `tests/conformance/config/` from that commit without
modifying the Styio checkout. The corpus must contain positive and negative
case directories. Each case needs `styio.toml`, its sole top-level `.styio`
or `.io` source (or exactly one `entry.styio` or `entry.io` if there are
multiple sources), and exactly one of
`expected.ir.json` (raw canonical bytes) or `expected.diagnostics.json`
(an ordered array of primary `{code, file, line, column}` records). Paths in
diagnostics are case-relative and line and column are one-based. Only when
the Rust diagnostic has no `file` does the runner use the case entry. The driver runs
in the case directory with the relative entry path as its only argument. It
must invoke the pinned C++ compiler, preserve stdout byte-for-byte and exit 0
on success, or normalize actual C++ diagnostics to the same JSON array on
stderr and exit 1 on compilation failure. Other failures must not be reported
as diagnostics. The runner checks both implementations against the same
goldens, including the complete array of primary diagnostics.

## License

Apache-2.0. See [LICENSE](LICENSE).
