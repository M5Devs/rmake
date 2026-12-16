#!/usr/bin/env python3
"""
Cross-platform bootstrap script for RMake.
Requires only Python 3 standard library, rustc, and ninja.
Zero external dependencies.

On Unix hosts the native C fast-path kernels in ``c_src/`` are compiled with
the system C compiler and archived into ``librmake_c.a``, then linked into
both the bootstrap compiler and the final binary. Windows builds skip the C
step and use the ``std`` fallbacks in ``src/native.rs``.
"""
import glob
import os
import sys
import shutil
import subprocess

C_SOURCES = "c_src"
C_OBJECTS_DIR = ".rmake-c-obj"
C_ARCHIVE = "librmake_c.a"


def check_tool(name, install_hint):
    if not shutil.which(name):
        print(f"error: '{name}' not found in PATH.", file=sys.stderr)
        print(f"Please install it:\n{install_hint}", file=sys.stderr)
        sys.exit(1)


def cleanup(files, directories):
    for f in files:
        if os.path.exists(f):
            try:
                os.remove(f)
            except OSError:
                pass
    for d in directories:
        shutil.rmtree(d, ignore_errors=True)


def build_c_kernels():
    """Compile c_src/*.c with -O3 and archive them into librmake_c.a."""
    cc = os.environ.get("CC", "cc")
    check_tool(cc, "  Install a C compiler (gcc or clang).")
    check_tool("ar", "  Install binutils (ar).")

    print(f"==> Compiling native C fast-path kernels with {cc}...")
    shutil.rmtree(C_OBJECTS_DIR, ignore_errors=True)
    os.makedirs(C_OBJECTS_DIR)

    objects = []
    for source in sorted(glob.glob(os.path.join(C_SOURCES, "*.c"))):
        stem = os.path.splitext(os.path.basename(source))[0]
        obj = os.path.join(C_OBJECTS_DIR, stem + ".o")
        subprocess.run(
            [cc, "-O3", "-fPIC", "-std=c11", "-Wall", "-Wextra",
             "-c", source, "-o", obj],
            check=True,
        )
        objects.append(obj)
    subprocess.run(["ar", "rcs", C_ARCHIVE, *objects], check=True)


def main():
    print("==> [RMake Bootstrap] Starting zero-dependency bootstrap...")

    # 1. Early toolchain checks (Fail-Fast)
    check_tool("rustc", "  Install Rust: https://rustup.rs")
    check_tool("ninja", (
        "  - Ubuntu/Debian: sudo apt install ninja-build\n"
        "  - Arch Linux:    sudo pacman -S ninja\n"
        "  - macOS:         brew install ninja\n"
        "  - Windows:       winget install Ninja-build.Ninja (or choco install ninja)"
    ))

    exe_suffix = ".exe" if sys.platform == "win32" else ""
    bootstrap_bin = f"rmake-bootstrap{exe_suffix}"
    tests_bin = f"rmake-tests{exe_suffix}"
    final_bin = f"rmake{exe_suffix}"

    run_tests = "--test" in sys.argv
    native_link = []
    cleanup_dirs = []

    if sys.platform != "win32":
        build_c_kernels()
        native_link = ["-L", ".", "-l", "static=rmake_c"]
        cleanup_dirs.append(C_OBJECTS_DIR)

    try:
        # 2. Build temporary bootstrap compiler
        print("==> Compiling rmake-bootstrap via rustc...")
        subprocess.run(
            ["rustc", "--edition", "2021", "src/main.rs", "-o", bootstrap_bin,
             "-D", "warnings", *native_link],
            check=True
        )

        # 3. Use bootstrap binary to build the final production release
        print("==> Building production rmake via RMakefile...")
        subprocess.run([os.path.join(".", bootstrap_bin), "build", "--release"], check=True)
        # rustc may write an extensionless PE image even when the requested
        # output ends in .exe. Normalize the name before the CLI tests run.
        if sys.platform == "win32" and not os.path.exists(final_bin):
            extensionless = os.path.join(".", "rmake")
            if os.path.exists(extensionless):
                os.replace(extensionless, final_bin)

        # 4. Optional test suite run. CLI integration tests invoke ./rmake, so
        # the production binary must exist before the test suite starts.
        if run_tests:
            print("==> Compiling and running self-hosted test suite...")
            subprocess.run(
                ["rustc", "--test", "--edition", "2021", "src/main.rs",
                 "-o", tests_bin, "-D", "warnings", *native_link],
                check=True
            )
            subprocess.run([os.path.join(".", tests_bin)], check=True)
            print("==> All tests passed successfully!")

        print(f"==> [RMake Bootstrap] Success! Production binary ready: ./{final_bin}")

    finally:
        # 5. Clean up temporary intermediates (the C archive is rebuilt by RMake).
        cleanup([bootstrap_bin, tests_bin, C_ARCHIVE], cleanup_dirs)


if __name__ == "__main__":
    main()
