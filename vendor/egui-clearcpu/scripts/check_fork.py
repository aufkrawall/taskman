#!/usr/bin/env python3
"""Quality gate for the crates the clearcpu fork changes.

Runs fmt, clippy and the tests; see llm-wiki/build.md. Upstream's demo, plot and example
crates are left out on purpose: the fork does not change them.

    python scripts/check_fork.py          # check
    python scripts/check_fork.py --fix    # format, then check
"""

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES = [
    "emath",
    "ecolor",
    "epaint",
    "epaint_default_fonts",
    "egui",
    "egui-winit",
    "egui_glow",
    "egui-wgpu",
    "eframe",
    "egui_software",
]
# `software` is not a default feature of eframe, so it needs its own build.
SOFTWARE = [
    "-p",
    "eframe",
    "--no-default-features",
    "--features",
    "accesskit,default_fonts,software,wayland,x11",
]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--fix", action="store_true", help="format instead of checking the format")
    args = parser.parse_args()

    cargo = shutil.which("cargo") or shutil.which("cargo", path=str(Path.home() / ".cargo" / "bin"))
    if cargo is None:
        print("cargo not found; install Rust with rustup", file=sys.stderr)
        return 1
    # The rustup shims are next to cargo; cargo itself has to find them too.
    env = dict(os.environ, PATH=os.pathsep.join([str(Path(cargo).parent), os.environ["PATH"]]))

    crates = [arg for name in CRATES for arg in ("-p", name)]
    deny = ["--", "-D", "warnings"]
    steps = [
        ("format", ["fmt", *crates] + ([] if args.fix else ["--", "--check"])),
        ("clippy", ["clippy", *crates, "--all-targets", *deny]),
        ("clippy, software renderer", ["clippy", *SOFTWARE, "--all-targets", *deny]),
        (
            "clippy, eframe all renderers",
            ["clippy", "-p", "eframe", "--features", "software,wgpu,glow", "--all-targets", *deny],
        ),
        (
            "clippy, epaint color_fonts",
            ["clippy", "-p", "epaint", "--features", "color_fonts", "--all-targets", *deny],
        ),
        # The GPU tests of these two are run by hand, so make sure that they still build.
        ("clippy, egui_kittest", ["clippy", "-p", "egui_kittest", "--all-features", "--all-targets", *deny]),
        (
            "clippy, egui_glow",
            ["clippy", "-p", "egui_glow", "--features", "winit,wayland,x11", "--all-targets", *deny],
        ),
        ("tests", ["test", "--no-fail-fast", *crates]),
        ("tests, software renderer", ["test", "--no-fail-fast", *SOFTWARE]),
    ]

    # Check that enabling `software` alongside web features never breaks wasm32 builds
    # when the wasm32 target stdlib is installed on this host.
    rustup = shutil.which("rustup") or shutil.which("rustup", path=str(Path(cargo).parent))
    has_wasm = False
    if rustup is not None:
        probe = subprocess.run(
            [rustup, "target", "list", "--installed"],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
        )
        has_wasm = probe.returncode == 0 and "wasm32-unknown-unknown" in probe.stdout.splitlines()
    if has_wasm:
        steps.append(
            (
                "check, eframe wasm32 + software feature",
                [
                    "check",
                    "-p",
                    "eframe",
                    "--target",
                    "wasm32-unknown-unknown",
                    "--no-default-features",
                    "--features",
                    "default_fonts,glow,software",
                ],
            )
        )
    else:
        print("note: skipping wasm32 eframe check (wasm32-unknown-unknown target not installed)")
    failed = []
    for name, command in steps:
        print(f"==> {name}: cargo {' '.join(command)}", flush=True)
        if subprocess.run([cargo, *command], cwd=ROOT, env=env).returncode != 0:
            failed.append(name)

    if failed:
        print(f"FAILED: {', '.join(failed)}", file=sys.stderr)
        return 1
    print("fork gate: OK")
    return 0


if __name__ == "__main__":
    sys.exit(main())
