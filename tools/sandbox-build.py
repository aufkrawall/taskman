#!/usr/bin/env python3
"""Sandboxed build wrapper for TRusty Task Man.

Usage: python tools/sandbox-build.py -- cargo build --workspace
Sets CARGO_HOME to target/cargo-home and adds --offline to cargo commands.
egui-clearcpu is vendored at vendor/egui-clearcpu (path dependency).
"""
import os, subprocess, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_HOME = ROOT / "target" / "cargo-home"

def main(argv):
    if "--" not in argv:
        raise SystemExit("usage: sandbox-build.py -- <command ...>")
    command = argv[argv.index("--") + 1:]
    if not command:
        raise SystemExit("no command after --")
    env = os.environ.copy()
    env["CARGO_HOME"] = str(CARGO_HOME)
    CARGO_HOME.mkdir(parents=True, exist_ok=True)
    if command[0] == "cargo" and "--offline" not in command:
        if len(command) > 1 and not command[1].startswith("-"):
            command = [command[0], command[1], "--offline"] + command[2:]
        else:
            command = [command[0], "--offline"] + command[1:]
    return subprocess.run(command, cwd=ROOT, env=env).returncode

if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
