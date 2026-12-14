#!/usr/bin/env python3
"""Zero-dependency bootstrap for RMake.

Compiles a minimal rmake with rustc, then uses it to build the full release
binary from the root RMakefile. Pass --test to also compile and run the test
suite.
"""

import os
import shutil
import subprocess
import sys

ROOT = os.path.dirname(os.path.abspath(__file__))
EXE = ".exe" if os.name == "nt" else ""


def run(command):
    print("+", " ".join(command))
    subprocess.run(command, cwd=ROOT, check=True)


def main():
    if shutil.which("rustc") is None:
        sys.exit("error: rustc not found in PATH")

    print("==> Bootstrapping rmake with rustc")
    run(
        [
            "rustc",
            "--edition",
            "2021",
            "-D",
            "warnings",
            "-C",
            "debuginfo=0",
            "src/main.rs",
            "-o",
            f"rmake-bootstrap{EXE}",
        ]
    )

    print("==> Building the full release binary with rmake")
    run([os.path.join(ROOT, f"rmake-bootstrap{EXE}"), "build", "--release"])

    full_binary = os.path.join(ROOT, f"rmake{EXE}")
    if EXE and not os.path.exists(full_binary):
        fallback = os.path.join(ROOT, "rmake")
        if os.path.exists(fallback):
            shutil.copy2(fallback, full_binary)

    if "--test" in sys.argv[1:]:
        print("==> Compiling and running the test suite")
        run(
            [
                "rustc",
                "--edition",
                "2021",
                "-D",
                "warnings",
                "--test",
                "src/main.rs",
                "-o",
                f"rmake-tests{EXE}",
            ]
        )
        run([os.path.join(ROOT, f"rmake-tests{EXE}")])

    print(f"==> Done: {os.path.join(ROOT, f'rmake{EXE}')}")


if __name__ == "__main__":
    main()
