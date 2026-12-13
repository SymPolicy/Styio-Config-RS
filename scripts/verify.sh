#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets --all-features -- -D warnings
cargo test --locked --workspace --all-features
cargo test --locked --no-default-features
if command -v rustup >/dev/null && rustup target list --installed | grep -qx wasm32-unknown-unknown; then
    cargo check --locked -p styio-config --target wasm32-unknown-unknown --all-features
else
    printf '%s\n' 'WASM check skipped: install wasm32-unknown-unknown with rustup.'
fi
cargo package --locked --allow-dirty -p styio-config
