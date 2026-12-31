from __future__ import annotations

import importlib.util
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "player_package", ROOT / "scripts" / "player-package.py",
)
assert SPEC is not None and SPEC.loader is not None
player_package = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(player_package)


class PlayerPackageUnicodePathTests(unittest.TestCase):
    def test_objdump_receives_ascii_filename_and_unicode_working_directory(self) -> None:
        with tempfile.TemporaryDirectory(prefix="OpenJOC package — 日本語 ") as temporary_name:
            binary_dir = Path(temporary_name) / "bundle with spaces — 日本語" / "bin"
            binary_dir.mkdir(parents=True)
            executable = binary_dir / "mpv.exe"
            executable.touch()

            calls: list[tuple[list[str], dict[str, object]]] = []

            def fake_run(command: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
                calls.append((command, kwargs))
                output = "pei-x86-64\n" if "-f" in command else "DLL Name: KERNEL32.dll\n"
                return subprocess.CompletedProcess(command, 0, output)

            with (
                mock.patch.object(player_package.shutil, "which", return_value="C:/msys64/bin/objdump.exe"),
                mock.patch.object(player_package.subprocess, "run", side_effect=fake_run),
            ):
                format_output = player_package.objdump_output(executable, "-f")
                imports = player_package.pe_imports(executable)

            self.assertIn("pei-x86-64", format_output)
            self.assertEqual(imports, ["KERNEL32.dll"])
            self.assertEqual(len(calls), 2)
            for command, kwargs in calls:
                self.assertEqual(command[-1], "mpv.exe")
                self.assertFalse(any("日本語" in argument or " " in argument for argument in command))
                self.assertEqual(kwargs["cwd"], binary_dir)
            self.assertEqual(calls[0][0][1:], ["-f", "mpv.exe"])
            self.assertEqual(calls[1][0][1:], ["-p", "mpv.exe"])

    def test_explicit_objdump_uses_trusted_absolute_tool_not_runtime_path(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_name:
            base = Path(temporary_name)
            root = base / "package"
            root.mkdir()
            tool = base / "host-tools" / "objdump.exe"
            tool.parent.mkdir()
            tool.touch()
            tool.chmod(0o700)
            executable = root / "mpv.exe"
            executable.touch()
            with mock.patch.object(player_package.shutil, "which", side_effect=AssertionError("unexpected PATH lookup")), \
                 mock.patch.object(player_package, "run", return_value="DLL Name: KERNEL32.dll\n") as run:
                objdump = player_package.resolve_windows_objdump(root, tool)
                self.assertEqual(player_package.pe_imports(executable, objdump=objdump), ["KERNEL32.dll"])
                run.assert_called_once_with([str(tool.resolve()), "-p", "mpv.exe"], cwd=root)

    def test_explicit_objdump_rejects_invalid_or_untrusted_paths(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_name:
            base = Path(temporary_name)
            root = base / "package"
            root.mkdir()
            bundled = root / "objdump.exe"
            bundled.touch()
            bundled.chmod(0o700)
            for path in (Path("objdump.exe"), base / "missing.exe", base, bundled):
                with self.subTest(path=path), self.assertRaises(SystemExit):
                    player_package.resolve_windows_objdump(root, path)
            if os.name != "nt":
                not_executable = base / "not-executable"
                not_executable.touch()
                with self.assertRaises(SystemExit):
                    player_package.resolve_windows_objdump(root, not_executable)

    def test_windows_objdump_option_rejected_on_other_platforms(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_name:
            for platform in ("linux-x86_64", "macos-arm64"):
                with self.subTest(platform=platform):
                    result = subprocess.run([
                        sys.executable, str(ROOT / "scripts" / "player-package.py"), "verify",
                        "--root", temporary_name, "--platform", platform,
                        "--windows-objdump", sys.executable,
                    ], capture_output=True, text=True, check=False)
                    self.assertEqual(result.returncode, 1, result.stderr)
                    self.assertIn("--windows-objdump is only valid on windows-x64", result.stderr)

    def test_dependency_closure_uses_explicit_tool_and_still_rejects_missing_dll(self) -> None:
        with tempfile.TemporaryDirectory() as temporary_name:
            root = Path(temporary_name)
            binary_dir = root / "bin"
            binary_dir.mkdir()
            exe = binary_dir / "mpv.exe"
            dll = binary_dir / "synthetic-test-dependency.dll"
            exe.touch()
            dll.touch()
            tool = str(root.parent / "objdump.exe")
            def imports(owner, *, objdump):
                self.assertEqual(objdump, tool)
                return [dll.name] if owner == exe.resolve() else ["KERNEL32.dll"]
            with mock.patch.object(player_package, "pe_imports", side_effect=imports):
                bundled, external = player_package.verify_windows_dependency_closure_from_roots(root, [exe], objdump=tool)
                self.assertEqual(bundled, [dll.name])
                self.assertEqual(external, ["KERNEL32.dll"])
                dll.unlink()
                with self.assertRaisesRegex(SystemExit, "missing bundled PE dependency"):
                    player_package.verify_windows_dependency_closure_from_roots(root, [exe], objdump=tool)

    def test_objdump_uses_byte_identical_copy_for_unicode_pe_basename(self) -> None:
        with tempfile.TemporaryDirectory(prefix="OpenJOC package — 日本語 ") as temporary_name:
            binary_dir = Path(temporary_name) / "bundle with spaces — 日本語" / "bin"
            binary_dir.mkdir(parents=True)
            executable = binary_dir / "日本語.dll"
            executable.write_bytes(b"byte-identical PE fixture")
            inspected: list[tuple[list[str], Path, bytes]] = []

            def fake_run(command: list[str], *, cwd: Path) -> str:
                copy_path = cwd / command[-1]
                inspected.append((command, cwd, copy_path.read_bytes()))
                return "pei-x86-64"

            with (
                mock.patch.object(player_package.shutil, "which", return_value="C:/msys64/bin/objdump.exe"),
                mock.patch.object(player_package, "run", side_effect=fake_run),
            ):
                output = player_package.objdump_output(executable, "-f")

            self.assertEqual(output, "pei-x86-64")
            self.assertEqual(len(inspected), 1)
            command, cwd, copied_bytes = inspected[0]
            self.assertEqual(command[-1], "inspection.bin")
            self.assertTrue(all(argument.isascii() for argument in command))
            self.assertEqual(cwd.parent, binary_dir)
            self.assertTrue(cwd.name.startswith(".openjoc-objdump-"))
            self.assertEqual(copied_bytes, executable.read_bytes())
            self.assertFalse((cwd / command[-1]).exists(), "temporary inspection copy should be removed")
            self.assertTrue(executable.is_file(), "static inspection must not move or alter the actual package file")


if __name__ == "__main__":
    unittest.main()
