#!/usr/bin/env python3
"""Run RMake's test suite on a headless Colab VM via `google-colab-cli`.

The CLI (`uv tool install google-colab-cli`) turns a Colab runtime into a
remote shell, so the whole loop happens from the terminal: pack this working
tree, provision a runtime, install the toolchain there, run
`./bootstrap.sh --test`, print the output, release the VM.

    scripts/colab_test.py                      # CPU runtime, tests, then stop
    scripts/colab_test.py --gpu T4 --keep      # GPU runtime, keep it for `colab ssh`

Authentication is the CLI's own (OAuth2 or `--auth adc`); run `colab sessions`
once to confirm it works before relying on this script.
"""

import argparse
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SKIP = {".git", "build", "host", "target", ".rmake-c-obj", ".openhands"}
SKIP_SUFFIX = (".rlib", ".rmeta", ".a", ".o")

REMOTE_SCRIPT = r"""
import subprocess

def sh(cmd, timeout=2400):
    print("+ " + cmd[:160], flush=True)
    p = subprocess.run(cmd, shell=True, capture_output=True, text=True, timeout=timeout)
    for stream in (p.stdout, p.stderr):
        if stream:
            print(stream[-8000:], flush=True)
    print("rc=%d" % p.returncode, flush=True)
    return p.returncode

sh("rm -rf /content/rmake && mkdir -p /content/rmake && "
   "tar -xzf /content/rmake-src.tar.gz -C /content/rmake")
sh("command -v rustc || (curl -sSf https://sh.rustup.rs -o /tmp/ru.sh && "
   "sh /tmp/ru.sh -y --profile minimal --default-toolchain stable)", timeout=1200)
sh("command -v ninja || (apt-get update -qq && apt-get install -y ninja-build)", timeout=1200)
sh("$HOME/.cargo/bin/rustup target add wasm32-unknown-unknown", timeout=600)
sh("cd /content/rmake && export PATH=$HOME/.cargo/bin:$PATH && " + COMMAND, timeout=2400)
"""


def run(args, **kwargs):
    return subprocess.run(args, text=True, **kwargs)


def colab(args, capture=False, check=True):
    argv = ["colab", *args]
    print("+ " + " ".join(argv), flush=True)
    result = run(argv, capture_output=capture)
    if check and result.returncode != 0:
        sys.exit("colab %s failed (exit %d)" % (args[0], result.returncode))
    return result


def pack(destination):
    with tarfile.open(destination, "w:gz") as archive:
        for entry in sorted(os.listdir(REPO_ROOT)):
            if entry in SKIP or entry.endswith(SKIP_SUFFIX):
                continue
            archive.add(os.path.join(REPO_ROOT, entry), arcname=entry)
    return destination


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--session", "-s", default="rmake")
    parser.add_argument("--gpu", default=None, help="T4, L4, A100, ...")
    parser.add_argument("--keep", action="store_true", help="leave the runtime running")
    parser.add_argument("--command", default="./bootstrap.sh --test")
    args = parser.parse_args()

    if shutil.which("colab") is None:
        sys.exit("colab not found; install it with `uv tool install google-colab-cli`")

    live = colab(["status", "-s", args.session], capture=True, check=False)
    if live.returncode != 0:
        create = ["new", "-s", args.session]
        if args.gpu:
            create += ["--gpu", args.gpu]
        colab(create)

    try:
        with tempfile.TemporaryDirectory() as tmp:
            tarball = pack(os.path.join(tmp, "rmake-src.tar.gz"))
            script = os.path.join(tmp, "remote_test.py")
            with open(script, "w") as handle:
                handle.write("COMMAND = %r\n\n%s" % (args.command, REMOTE_SCRIPT))
            colab(["upload", "-s", args.session, tarball, "/content/rmake-src.tar.gz"])
            colab(["exec", "-s", args.session, "--timeout", "600", "-f", script])
    finally:
        if not args.keep:
            colab(["stop", "-s", args.session], check=False)


if __name__ == "__main__":
    main()
