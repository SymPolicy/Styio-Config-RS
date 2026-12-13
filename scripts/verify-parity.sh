#!/bin/sh
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: sh scripts/verify-parity.sh ABSOLUTE_STYIO_REPO FULL_COMMIT ABSOLUTE_COMPILER_DRIVER" >&2
    exit 2
fi
case "$1" in /*) ;; *) echo "Styio repository path must be absolute" >&2; exit 2 ;; esac
case "$3" in /*) ;; *) echo "compiler driver path must be absolute" >&2; exit 2 ;; esac
revision=$(git -C "$1" rev-parse --verify --end-of-options "$2^{commit}")
if [ "$2" != "$revision" ]; then
    echo "Pass the full Styio commit ID, not a branch, tag, or abbreviated revision" >&2
    exit 2
fi
corpus=tests/conformance/config
if [ "$(git -C "$1" cat-file -t "$revision:$corpus" 2>/dev/null || true)" != tree ]; then
    echo "Styio $revision has no corpus tree at $corpus" >&2
    exit 1
fi
if [ ! -f "$3" ] || [ ! -x "$3" ]; then
    echo "Compiler driver must be an executable file" >&2
    exit 2
fi

work=$(mktemp -d)
trap 'rm -f "$work/corpus.tar"; find "$work" -depth -delete' EXIT
git -C "$1" archive --format=tar -o "$work/corpus.tar" "$revision" "$corpus"
tar -xf "$work/corpus.tar" -C "$work"
echo "Checking Styio $revision corpus against Rust and the supplied compiler driver"
cd "$(dirname "$0")/.."
STYIO_PARITY_CORPUS="$work/$corpus" STYIO_PARITY_COMPILER="$3" \
    cargo test --locked --test styio_parity -- --ignored --nocapture
