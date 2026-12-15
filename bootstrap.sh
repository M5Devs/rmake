#!/usr/bin/env bash
set -euo pipefail

echo "==> [RMake Bootstrap] Starting zero-dependency bootstrap..."

# 1. Early toolchain checks (Fail-Fast)
if ! command -v rustc >/dev/null 2>&1; then
    echo >&2 "error: 'rustc' not found in PATH."
    echo >&2 "Please install Rust toolchain: https://rustup.rs"
    exit 1
fi

if ! command -v ninja >/dev/null 2>&1; then
    echo >&2 "error: 'ninja' not found in PATH."
    echo >&2 "Please install ninja-build:"
    echo >&2 "  - Ubuntu/Debian: sudo apt install ninja-build"
    echo >&2 "  - Arch Linux:    sudo pacman -S ninja"
    echo >&2 "  - Fedora:        sudo dnf install ninja-build"
    echo >&2 "  - macOS:         brew install ninja"
    exit 1
fi

# Automatic cleanup on exit (even on failure/Ctrl+C)
cleanup() {
    rm -f rmake-bootstrap rmake-tests
}
trap cleanup EXIT

RUN_TESTS=false
if [[ "${1:-}" == "--test" ]]; then
    RUN_TESTS=true
fi

# 2. Build temporary bootstrap compiler
echo "==> Compiling rmake-bootstrap via rustc..."
rustc --edition 2021 src/main.rs -o rmake-bootstrap -D warnings

# 3. Use bootstrap binary to build the final production release
echo "==> Building production rmake via RMakefile..."
./rmake-bootstrap build --release

# 4. Optional test suite run. CLI integration tests invoke ./rmake, so the
# production binary must exist before the test suite starts.
if [ "$RUN_TESTS" = true ]; then
    echo "==> Compiling and running self-hosted test suite..."
    rustc --test --edition 2021 src/main.rs -o rmake-tests -D warnings
    ./rmake-tests
    echo "==> All tests passed successfully!"
fi

echo "==> [RMake Bootstrap] Success! Production binary ready: ./rmake"
