#!/usr/bin/env python3
"""Sandboxed cargo wrapper for TRusty Task Man.

Usage: python tools/sandbox-build.py -- cargo build --workspace
Adds --offline to cargo commands and sets CARGO_NET_OFFLINE=true.
Does NOT override CARGO_HOME — the default ~/.cargo registry cache is
readable inside the sandbox and overriding it with an empty directory
breaks dependency resolution. For full release builds use build.py
directly, which auto-detects the sandbox.
"""
import os, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

def main(argv):
    if "--" not in argv:
        raise SystemExit("usage: sandbox-build.py -- <command ...>")
    command = argv[argv.index("--") + 1:]
    if not command:
        raise SystemExit("no command after --")
    env = os.environ.copy()
    env["CARGO_NET_OFFLINE"] = "true"
    if command[0].endswith("cargo") or command[0] == "cargo" and "--offline" not in command:
        if len(command) > 1 and not command[1].startswith("-"):
            command = [command[0], command[1], "--offline"] + command[2:]
        else:
            command = [command[0], "--offline"] + command[1:]
    return subprocess.run(command, cwd=ROOT, env=env).returncode

if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
