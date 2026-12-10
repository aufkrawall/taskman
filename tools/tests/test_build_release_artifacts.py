"""`--finalize-dist` writes usable sidecars and refuses an incomplete release."""

import argparse
import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location(
    "taskman_build", ROOT / "build.py"
)
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)

VERSION = "0.1.37"


def expected_entries() -> list[list[str]]:
    """Every artifact a complete release ships, as accepted name alternatives."""
    return [
        [f"taskman-v{VERSION}-windows-x86_64.zip"],
        [f"taskman-v{VERSION}-windows-x86_64-setup.exe"],
        [f"taskman-v{VERSION}-windows-arm64.zip"],
        [f"taskman-v{VERSION}-windows-arm64-setup.exe"],
        [
            f"taskman-v{VERSION}-linux-x86_64.tar.gz",
            f"taskman-v{VERSION}-linux-x86_64-musl.tar.gz",
        ],
        [f"taskman-v{VERSION}-linux-arm64.tar.gz"],
        [f"taskman-v{VERSION}-arch-x86_64.pkg.tar.zst"],
        [f"taskman-v{VERSION}-debian-ubuntu-x86_64.deb"],
        [f"taskman-v{VERSION}-fedora-x86_64.rpm"],
        [f"taskman-v{VERSION}-debian-ubuntu-arm64.deb"],
        [f"taskman-v{VERSION}-fedora-arm64.rpm"],
    ]


class ReleaseArtifactNamesTests(unittest.TestCase):
    def test_the_set_is_every_artifact_the_release_ships(self):
        self.assertEqual(build.release_artifact_names(VERSION), expected_entries())


class MissingReleaseArtifactsTests(unittest.TestCase):
    def test_an_artifact_without_a_sidecar_is_reported_by_the_sidecar_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            for alternatives in expected_entries():
                (dist / alternatives[0]).write_bytes(b"artifact")

            missing = build.missing_release_artifacts(VERSION, dist)

            self.assertIn(f"taskman-v{VERSION}-windows-arm64.zip.sha256", missing)
            # One sidecar per artifact, and nothing else.
            self.assertEqual(len(missing), len(expected_entries()))
            self.assertTrue(all(name.endswith(".sha256") for name in missing))

    def test_an_absent_artifact_is_reported_by_its_own_name(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            for alternatives in expected_entries():
                for name in alternatives:
                    (dist / name).write_bytes(b"artifact")
                    (dist / f"{name}.sha256").write_text("x\n", encoding="utf-8")

            (dist / f"taskman-v{VERSION}-fedora-arm64.rpm").unlink()

            self.assertEqual(
                build.missing_release_artifacts(VERSION, dist),
                [f"taskman-v{VERSION}-fedora-arm64.rpm"],
            )

    def test_a_complete_dist_reports_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            for alternatives in expected_entries():
                for name in alternatives:
                    (dist / name).write_bytes(b"artifact")
                    (dist / f"{name}.sha256").write_text("x\n", encoding="utf-8")

            self.assertEqual(build.missing_release_artifacts(VERSION, dist), [])

    def test_the_musl_tarball_stands_in_for_the_glibc_one(self):
        with tempfile.TemporaryDirectory() as tmp:
            dist = Path(tmp)
            gnu = f"taskman-v{VERSION}-linux-x86_64.tar.gz"
            musl = f"taskman-v{VERSION}-linux-x86_64-musl.tar.gz"
            for alternatives in expected_entries():
                for name in alternatives:
                    (dist / name).write_bytes(b"artifact")
                    (dist / f"{name}.sha256").write_text("x\n", encoding="utf-8")

            (dist / gnu).unlink()
            (dist / f"{gnu}.sha256").unlink()

            # The musl artifact is present, so the slot is filled.
            self.assertEqual(build.missing_release_artifacts(VERSION, dist), [])


class CompletenessRequiredTests(unittest.TestCase):
    """A bare `python build.py` has to leave the whole release behind."""

    NARROWING = (
        "host_only",
        "linux_only",
        "windows_only",
        "no_package",
        "no_windows",
        "no_arm64",
        "no_arch_package",
        "no_distro_packages",
        "allow_missing",
    )

    @staticmethod
    def args(**overrides) -> argparse.Namespace:
        flags = dict.fromkeys((*CompletenessRequiredTests.NARROWING, "require_all_targets"), False)
        flags.update(overrides)
        return argparse.Namespace(**flags)

    def test_a_bare_run_requires_the_whole_release(self):
        self.assertTrue(build.completeness_required(self.args()))

    def test_every_switch_that_leaves_an_artifact_out_drops_the_requirement(self):
        for switch in self.NARROWING:
            with self.subTest(switch=switch):
                self.assertFalse(build.completeness_required(self.args(**{switch: True})))

    def test_require_all_targets_wins_over_allow_missing(self):
        self.assertTrue(
            build.completeness_required(
                self.args(require_all_targets=True, allow_missing=True)
            )
        )


class SidecarTests(unittest.TestCase):
    def test_the_sidecar_is_in_sha256sum_format(self):
        with tempfile.TemporaryDirectory() as tmp:
            artifact = Path(tmp) / f"taskman-v{VERSION}-linux-arm64.tar.gz"
            artifact.write_bytes(b"payload")

            build.write_sidecar(artifact)

            sidecar = Path(tmp) / f"{artifact.name}.sha256"
            text = sidecar.read_text(encoding="utf-8")
            digest = hashlib.sha256(b"payload").hexdigest()
            # `sha256sum -c` reads `<hex>`, two spaces, then the file name.
            self.assertEqual(text, f"{digest}  {artifact.name}\n")


if __name__ == "__main__":
    unittest.main()
