"""The deb/rpm packages are staged on a POSIX filesystem, a WSL distro included."""

import importlib.util
from pathlib import Path
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "taskman_build", Path(__file__).resolve().parents[2] / "build.py"
)
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)

WSL = r"C:\Windows\System32\wsl.exe"


class LinuxPackageHostTests(unittest.TestCase):
    def setUp(self):
        build.linux_package_host.cache_clear()

    def tearDown(self):
        build.linux_package_host.cache_clear()

    @patch.object(build.platform, "system", return_value="Linux")
    def test_a_linux_host_stages_in_process(self, *_):
        host = build.linux_package_host()
        self.assertIsNotNone(host)
        self.assertIsNone(host.wsl)
        self.assertEqual(host.label, "this host")

    @patch.object(build, "log")
    @patch.object(build, "wsl_exe", return_value=WSL)
    @patch.object(build.platform, "system", return_value="Windows")
    def test_a_windows_host_uses_a_wsl_distro_with_bash_and_python3(self, *_):
        with (
            patch.object(build, "wsl_distro_names", return_value=["Ubuntu"]),
            patch.object(build, "wsl_has_posix_packaging", return_value=True) as probe,
            patch.object(build, "wsl_path", return_value="/mnt/c/repo"),
        ):
            host = build.linux_package_host()
        self.assertIsNotNone(host)
        self.assertEqual(host.distro, "Ubuntu")
        self.assertEqual(host.root, "/mnt/c/repo")
        probe.assert_called_once_with(WSL, "Ubuntu")
        # `wsl.exe` has no environment of its own: the variables go to `env`,
        # one argv element each, so a value with spaces cannot be split.
        self.assertEqual(
            host.argv(["--version", "1.2.3"], {"SOURCE_DATE_EPOCH": "5"}),
            [
                WSL,
                "-d",
                "Ubuntu",
                "--",
                "env",
                "SOURCE_DATE_EPOCH=5",
                "python3",
                "/mnt/c/repo/tools/linux_packages.py",
                "--version",
                "1.2.3",
            ],
        )

    @patch.object(build, "log")
    @patch.object(build, "wsl_exe", return_value=WSL)
    @patch.object(build.platform, "system", return_value="Windows")
    def test_a_distro_without_python3_is_passed_over(self, *_):
        with (
            patch.object(build, "wsl_distro_names", return_value=["Ubuntu", "Debian"]),
            patch.object(
                build,
                "wsl_has_posix_packaging",
                side_effect=lambda _wsl, distro: distro == "Debian",
            ),
            patch.object(build, "wsl_path", return_value="/mnt/c/repo"),
        ):
            host = build.linux_package_host()
        self.assertEqual(host.distro, "Debian")

    @patch.object(build, "log")
    @patch.object(build, "wsl_exe", return_value=None)
    @patch.object(build.platform, "system", return_value="Windows")
    def test_without_wsl_there_is_nowhere_to_stage(self, *_):
        self.assertIsNone(build.linux_package_host())


class BuildDistroPackagesTests(unittest.TestCase):
    @patch.object(build, "log")
    @patch.object(build, "run", return_value=True)
    @patch.object(build, "linux_package_host")
    def test_a_windows_host_delegates_every_arch_in_one_call(self, host, run, *_):
        host.return_value = build.LinuxPackageHost(WSL, "Ubuntu", "/mnt/c/repo")
        targets = [(Path("/x/taskman"), "x86_64"), (Path("/y/taskman"), "arm64")]
        with patch.dict(build.os.environ, {"SOURCE_DATE_EPOCH": "1700"}):
            ok = build.build_distro_packages("0.1.39", targets, "release")

        self.assertTrue(ok)
        command = run.call_args[0][0]
        self.assertEqual(command[:6], [WSL, "-d", "Ubuntu", "--", "env", "SOURCE_DATE_EPOCH=1700"])
        self.assertIn("/mnt/c/repo/tools/linux_packages.py", command)
        self.assertIn("--no-arch-package", command)
        self.assertEqual(command[command.index("--version") + 1], "0.1.39")
        # Both architectures staged from the binaries this run cross-built.
        self.assertEqual(
            [command[i + 1] for i, arg in enumerate(command) if arg == "--arch"],
            ["x86_64", "arm64"],
        )

    @patch.object(build, "log")
    @patch.object(build, "linux_package_host", return_value=None)
    def test_no_posix_host_is_a_skip_naming_the_fix(self, _host, log):
        # Like a missing makepkg: the completeness check is what fails a release
        # run, and `--allow-missing` finishes without the packages.
        ok = build.build_distro_packages(
            "0.1.39", [(Path("/x/taskman"), "x86_64")], "release"
        )
        self.assertTrue(ok)
        message = log.call_args_list[0][0][0]
        self.assertIn("cannot stage", message)
        self.assertIn("WSL", message)

    @patch.object(build, "log")
    @patch.object(build, "linux_package_host", return_value=build.LinuxPackageHost())
    def test_a_linux_host_writes_both_packages_itself(self, _host, *_):
        with patch.object(build, "_write_distro_packages", return_value=True) as write:
            ok = build.build_distro_packages(
                "0.1.39",
                [(Path("/x/taskman"), "x86_64"), (Path("/y/taskman"), "arm64")],
                "release",
            )
        self.assertTrue(ok)
        self.assertEqual(
            [call.args[2] for call in write.call_args_list], ["x86_64", "arm64"]
        )

    @patch.object(build, "log")
    @patch.object(build, "linux_package_host", return_value=build.LinuxPackageHost())
    def test_a_failed_arch_fails_the_run(self, _host, *_):
        with patch.object(build, "_write_distro_packages", side_effect=[True, False]):
            self.assertFalse(
                build.build_distro_packages(
                    "0.1.39",
                    [(Path("/x/taskman"), "x86_64"), (Path("/y/taskman"), "arm64")],
                    "release",
                )
            )

    def test_no_built_linux_artifact_asks_for_no_package(self):
        self.assertTrue(build.build_distro_packages("0.1.39", [], "release"))


if __name__ == "__main__":
    unittest.main()
