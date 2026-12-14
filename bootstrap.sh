#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

if ! command -v rustc >/dev/null 2>&1; then
    echo "error: rustc not found in PATH" >&2
    exit 1
fi

run_tests=false
if [ "${1:-}" = "--test" ]; then
    run_tests=true
fi

echo "==> Bootstrapping rmake with rustc"
rustc --edition 2021 -D warnings -C debuginfo=0 src/main.rs -o rmake-bootstrap

echo "==> Building the full release binary with rmake"
./rmake-bootstrap build --release

if [ "$run_tests" = true ]; then
    echo "==> Compiling and running the test suite"
    rustc --edition 2021 -D warnings --test src/main.rs -o rmake-tests
    ./rmake-tests
fi

echo "==> Done: $(pwd)/rmake"
