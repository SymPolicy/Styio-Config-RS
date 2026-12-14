# Styio configuration C ABI

Build from the workspace root with `cargo build -p styio-config-ffi --release`.
Include `include/styio_config.h` and link `styio_config_ffi` from `target/release`.
Use the header from the same build as the library.

```c
#include "styio_config.h"
#include <stdio.h>
#define INPUT(s) ((styio_config_input){(const uint8_t *)(s), sizeof(s)-1})

int main(void) {
    styio_config_load_result loaded = styio_config_compile(
        INPUT("sample/demo"), INPUT("# echo : i64 := (n: i64) => n\n@export { echo }"));
    if (!loaded.snapshot) {
        fwrite(loaded.error.data, 1, loaded.error.len, stderr);
        styio_config_bytes_free(loaded.error);
        return 1;
    }
    styio_config_byte_result result = styio_config_call(
        loaded.snapshot, INPUT("sample/demo.echo"), INPUT("[42]"), 100, 32);
    styio_config_snapshot_free(loaded.snapshot);
    int failed = result.error.data != NULL;
    styio_config_bytes bytes = failed ? result.error : result.value;
    fwrite(bytes.data, 1, bytes.len, failed ? stderr : stdout);
    styio_config_bytes_free(bytes);
    return failed;
}
```

`styio_config_compile_file(INPUT("settings.styio"))` instead uses the nearest
enclosing `styio.toml`. An explicit `settings.io` selects that file with the
same module ID. A package-local import by name requires exactly one suffix.
Only supply trusted entry paths. Input slices are
borrowed UTF-8 for the call; `INPUT` is for string literals only. Calls take
a qualified exported rule name, a JSON array of positional arguments (at
most 16 MiB), and explicit step and depth budgets. Parse integer results
without converting through a double. `styio_config_snapshot_bytes` returns
canonical module JSON, not the result of an invocation.

Failures return a null snapshot or value and a JSON error with `code` and,
for compiler/runtime errors, `span`. No source, path or argument text is
included. Successful results may contain application data. Buffers have
explicit byte lengths, no terminator, and remain valid after snapshot release.
Free each non-null returned buffer once with `styio_config_bytes_free`, never
with `free`. Do not modify pointers or lengths. Keep the snapshot live until
all calls finish, then use `styio_config_snapshot_free` once. Both release
functions accept null. For reload, compile a replacement first; on failure
keep the existing handle. Synchronization and retirement belong to the host.

Rust hosts can instead use `styio_config::reload::HotReloadStore::<Settings>::load(
entry, "config")` with `eval`. `load_with_env(entry, "config", "APP_CONFIG")`
opts into a host-controlled file path override, checked again on each `reload()`.
An unset variable uses `entry`. `snapshot()` pins the current generation's
decoded `value` and `prepared` rules together. Each successful `reload()`
publishes a new generation; compilation, preparation, missing exports, type
errors and fields ignored by Serde leave the old generation in place. Use a
closed struct for `Settings`; maps or flattened fields can accept arbitrary keys.
