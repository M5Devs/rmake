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

CC_BIN="${CC:-cc}"
if ! command -v "$CC_BIN" >/dev/null 2>&1; then
    echo >&2 "error: C compiler '$CC_BIN' not found in PATH."
    echo >&2 "RMake's native fast-paths need a C compiler (gcc or clang)."
    exit 1
fi

if ! command -v ar >/dev/null 2>&1; then
    echo >&2 "error: 'ar' not found in PATH."
    echo >&2 "Please install binutils."
    exit 1
fi

# Automatic cleanup on exit (even on failure/Ctrl+C)
cleanup() {
    rm -f rmake-bootstrap rmake-tests librmake_c.a
    rm -rf .rmake-c-obj
}
trap cleanup EXIT

RUN_TESTS=false
if [[ "${1:-}" == "--test" ]]; then
    RUN_TESTS=true
fi

# 2. Compile the native C fast-path kernels into a static archive.
echo "==> Compiling native C fast-path kernels with $CC_BIN..."
rm -rf .rmake-c-obj
mkdir -p .rmake-c-obj
c_objects=()
for source in c_src/*.c; do
    object=".rmake-c-obj/$(basename "${source%.c}").o"
    "$CC_BIN" -O3 -fPIC -std=c11 -Wall -Wextra -c "$source" -o "$object"
    c_objects+=("$object")
done
ar rcs librmake_c.a "${c_objects[@]}"

# 3. Build temporary bootstrap compiler
echo "==> Compiling rmake-bootstrap via rustc..."
rustc --edition 2021 src/main.rs -o rmake-bootstrap -D warnings \
    -L . -l static=rmake_c

# 4. Use bootstrap binary to build the final production release
echo "==> Building production rmake via RMakefile..."
./rmake-bootstrap build --release

# 5. Optional test suite run. CLI integration tests invoke ./rmake, so the
# production binary must exist before the test suite starts.
if [ "$RUN_TESTS" = true ]; then
    echo "==> Compiling and running self-hosted test suite..."
    rustc --test --edition 2021 src/main.rs -o rmake-tests -D warnings \
        -L . -l static=rmake_c
    ./rmake-tests
    echo "==> All tests passed successfully!"
fi

echo "==> [RMake Bootstrap] Success! Production binary ready: ./rmake"
