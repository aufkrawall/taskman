"""The gate for the vendored winit and zbus forks, and the pin of the egui fork."""

import importlib.util
from pathlib import Path
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("taskman_build", ROOT / "build.py")
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class ForkTests(unittest.TestCase):
    def test_the_gate_covers_the_vendored_forks(self):
        steps = build.fork_gate_commands()
        self.assertTrue(all((cwd / "Cargo.toml").exists() for cwd, _ in steps))
        commands = [" ".join(cmd[1:]) for _, cmd in steps]
        self.assertEqual(
            commands,
            ["clippy --all-targets -- -D warnings", "test", "test --features p2p message"],
        )

    def test_the_old_zbus_is_the_patched_one(self):
        """RUSTSEC-2026-0724: a zbus 5 from crates.io would bring the flaw back."""
        lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
        old = [p for p in lock["package"] if p["name"] == "zbus" and p["version"] < "6"]
        self.assertTrue(all("source" not in p for p in old), old)

    def test_every_egui_crate_comes_from_the_same_fork_tag(self):
        """Mixing sources puts two incompatible copies of egui into the build.

        The fork is vendored as one tree at vendor/egui-clearcpu — one directory
        is one tag — so every egui crate must be a path pin into that tree and
        carry no registry or git source in Cargo.lock.
        """
        root = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
        app = tomllib.loads((ROOT / "crates/tm-app/Cargo.toml").read_text(encoding="utf-8"))
        lock = tomllib.loads((ROOT / "Cargo.lock").read_text(encoding="utf-8"))

        vendor = (ROOT / "vendor" / "egui-clearcpu").resolve()
        patches = {k: v for k, v in root["patch"]["crates-io"].items() if k not in {"winit", "zbus"}}
        pins = {}
        for name, pin in patches.items():
            self.assertIn("path", pin, f"{name} is not a vendored path pin: {pin}")
            pins[name] = (ROOT / pin["path"]).resolve()
        software = app["dev-dependencies"]["egui_software"]
        self.assertIn("path", software, f"egui_software is not a vendored path pin: {software}")
        pins["egui_software"] = (ROOT / "crates/tm-app" / software["path"]).resolve()
        for name, path in pins.items():
            self.assertTrue(path.is_relative_to(vendor), f"{name} is pinned outside {vendor}: {path}")
            self.assertTrue((path / "Cargo.toml").is_file(), f"{name}: {path}")

        ours = set(pins)
        sources = {p["name"]: p.get("source", "") for p in lock["package"] if p["name"] in ours}
        self.assertEqual(set(sources), ours)
        for name, source in sources.items():
            self.assertEqual(source, "", f"{name} must come from the vendored path, not {source!r}")

        # One vendored tree is one tag: every locked egui crate carries the
        # version the vendored workspace declares.
        fork = tomllib.loads((vendor / "Cargo.toml").read_text(encoding="utf-8"))
        version = fork["workspace"]["package"]["version"]
        for p in lock["package"]:
            if p["name"] in ours:
                self.assertEqual(p["version"], version, f"{p['name']} {p['version']} != vendored {version}")

    def test_the_apps_use_the_system_clipboard(self):
        """Without the feature egui fakes a clipboard, and everything still builds and passes."""
        for name, table in (("tm-app", None), ("tm-installer", "cfg(windows)")):
            manifest = tomllib.loads((ROOT / f"crates/{name}/Cargo.toml").read_text(encoding="utf-8"))
            if table:
                manifest = manifest["target"][table]
            self.assertIn("clipboard", manifest["dependencies"]["eframe"]["features"], name)


if __name__ == "__main__":
    unittest.main()
