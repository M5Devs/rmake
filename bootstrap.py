#!/usr/bin/env python3
"""
Cross-platform bootstrap script for RMake.
Requires only Python 3 standard library, rustc, and ninja.
Zero external dependencies.
"""
import os
import sys
import shutil
import subprocess

def check_tool(name, install_hint):
    if not shutil.which(name):
        print(f"error: '{name}' not found in PATH.", file=sys.stderr)
        print(f"Please install it:\n{install_hint}", file=sys.stderr)
        sys.exit(1)

def cleanup(files):
    for f in files:
        if os.path.exists(f):
            try:
                os.remove(f)
            except OSError:
                pass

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

    try:
        # 2. Build temporary bootstrap compiler
        print("==> Compiling rmake-bootstrap via rustc...")
        subprocess.run(
            ["rustc", "--edition", "2021", "src/main.rs", "-o", bootstrap_bin, "-D", "warnings"],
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
                ["rustc", "--test", "--edition", "2021", "src/main.rs", "-o", tests_bin, "-D", "warnings"],
                check=True
            )
            subprocess.run([os.path.join(".", tests_bin)], check=True)
            print("==> All tests passed successfully!")

        print(f"==> [RMake Bootstrap] Success! Production binary ready: ./{final_bin}")

    finally:
        # 5. Clean up temporary intermediate binaries
        cleanup([bootstrap_bin, tests_bin])

if __name__ == "__main__":
    main()
