from __future__ import annotations

import hashlib
import importlib.util
import io
import json
from pathlib import Path
import shutil
import sys
import tarfile
import tempfile
import unittest
from contextlib import redirect_stdout
from types import SimpleNamespace
from unittest.mock import patch
import zipfile


ROOT = Path(__file__).resolve().parents[2]
CLI = b"synthetic CLI bytes"
VERSION = "0.23.0"
METADATA = json.dumps({"packages": [{"name": "openjoc-cli", "version": VERSION}]})


def load_script(filename: str):
    spec = importlib.util.spec_from_file_location(filename, ROOT / "scripts" / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def archive_files(archive: Path) -> dict[str, bytes]:
    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as handle:
            return {name.split("/", 1)[1]: handle.read(name)
                    for name in handle.namelist() if not name.endswith("/")}
    with tarfile.open(archive, "r:gz") as handle:
        return {member.name.split("/", 1)[1]: handle.extractfile(member).read()
                for member in handle.getmembers() if member.isfile()}


class CliReleasePackageTests(unittest.TestCase):
    """Exercise the real packagers with synthetic binaries and tool responses."""

    def assert_cli_payload(self, files: dict[str, bytes], executable: str) -> None:
        self.assertEqual(files[f"bin/{executable}"], CLI)
        self.assertIn("LICENSE", files)
        self.assertIn("README.md", files)
        self.assertIn("THIRD_PARTY_NOTICES.md", files)
        self.assertIn("docs/hrtf.md", files)
        self.assertFalse(any(path.startswith(("include/", "lib/")) for path in files))

    def test_windows_and_linux_packages_require_only_cli_and_keep_manifest(self) -> None:
        module = load_script("package-platform-release.py")
        for target, (extension, executable) in module.TARGETS.items():
            with self.subTest(target=target), tempfile.TemporaryDirectory() as temporary:
                temp = Path(temporary)
                repo = temp / "repo"
                docs = set(module.PUBLIC_PATHS) | {"THIRD_PARTY_NOTICES.md", "docs/hrtf.md", "crates/openjoc-capi/include/openjoc.h"}
                for name in docs:
                    destination = repo / name
                    destination.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(ROOT / name, destination)
                binary = repo / "target" / "release" / executable
                binary.parent.mkdir(parents=True)
                binary.write_bytes(CLI)
                output = temp / "output"

                def run(args):
                    if args[:2] == ["cargo", "metadata"]:
                        return METADATA
                    if args == ["rustc", "-vV"]:
                        return f"host: {target}"
                    return "stub-revision"

                # Exercise installation-only artifacts: no SDK build output exists.
                with patch.object(module, "REPOSITORY", repo), patch.object(module, "run", run), patch.object(
                    sys, "argv", ["package", "--target", target, "--output", str(output)]
                ), redirect_stdout(io.StringIO()):
                    self.assertEqual(module.main(), 0)
                name = f"openjoc-{VERSION}-{target}"
                # Real workflow builds the workspace, so SDK artifacts may exist.
                # Repackage with them present and require the exact same bytes.
                for library in ("openjoc_capi.dll", "openjoc_capi.dll.lib", "openjoc_capi.lib",
                                "libopenjoc_capi.a", "libopenjoc_capi.so"):
                    (binary.parent / library).write_bytes(b"synthetic SDK library")
                second = temp / "second"
                with patch.object(module, "REPOSITORY", repo), patch.object(module, "run", run), patch.object(
                    sys, "argv", ["package", "--target", target, "--output", str(second)]
                ), redirect_stdout(io.StringIO()):
                    self.assertEqual(module.main(), 0)
                self.assertEqual((output / f"{name}.{extension}").read_bytes(),
                                 (second / f"{name}.{extension}").read_bytes())
                archive = output / f"{name}.{extension}"
                files = archive_files(archive)
                self.assert_cli_payload(files, executable)
                manifest = json.loads((output / f"{name}.manifest.json").read_text())
                self.assertEqual(manifest["artifact_sha256"], hashlib.sha256(archive.read_bytes()).hexdigest())
                self.assertEqual({record["path"] for record in manifest["files"]}, set(files))
                for record in manifest["files"]:
                    self.assertEqual(record["sha256"], hashlib.sha256(files[record["path"]]).hexdigest())

    def test_macos_package_excludes_sdk_and_keeps_verification(self) -> None:
        module = load_script("build-local-release.py")
        with tempfile.TemporaryDirectory() as temporary:
            temp = Path(temporary)
            repo = temp / "repo"
            for name in ("LICENSE", "README.md", "THIRD_PARTY_NOTICES.md", "Cargo.lock",
                         "docs/hrtf.md", "docs/CAPABILITIES.md", "docs/KNOWN_LIMITATIONS.md",
                         "docs/README.md", "scripts/verify-release-bundle.sh",
                         "crates/openjoc-capi/include/openjoc.h"):
                destination = repo / name
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / name, destination)
            output = temp / "output"

            def run(args, **kwargs):
                if args == ["git", "rev-parse", "HEAD"]:
                    return "a" * 40
                if args == ["rustc", "-vV"]:
                    return "rustc stub\nhost: aarch64-apple-darwin"
                if args == ["cargo", "-Vv"]:
                    return "cargo stub"
                if args[:2] == ["cargo", "metadata"]:
                    return METADATA
                if args[:2] == ["cargo", "build"]:
                    binary = Path(kwargs["env"]["CARGO_TARGET_DIR"]) / "release" / "openjoc"
                    binary.parent.mkdir(parents=True)
                    binary.write_bytes(CLI)
                    # The real workspace build also produces SDK libraries.
                    for library in ("libopenjoc_capi.a", "libopenjoc_capi.dylib"):
                        (binary.parent / library).write_bytes(b"synthetic SDK library")
                return ""

            def subprocess_run(args, *, stdout, **kwargs):
                if args[:2] == ["git", "archive"]:
                    with tarfile.open(fileobj=stdout, mode="w") as archive:
                        for child in repo.iterdir():
                            archive.add(child, arcname=child.name)
                    return SimpleNamespace()
                if args[0] == "codesign":
                    return SimpleNamespace(stderr="Signature=adhoc")
                self.fail(f"unexpected command: {args}")

            with patch.object(module, "REPOSITORY", repo), patch.object(module, "run", run), patch.object(
                module.subprocess, "run", subprocess_run
            ), patch.object(sys, "argv", ["package", "--output", str(output)]), redirect_stdout(io.StringIO()):
                self.assertEqual(module.main(), 0)
            name = f"openjoc-{VERSION}-aarch64-apple-darwin"
            files = archive_files(output / f"{name}.tar.gz")
            self.assert_cli_payload(files, "openjoc")
            payload = set(files) - {"RELEASE_MANIFEST.json", "SHA256SUMS"}
            manifest = json.loads(files["RELEASE_MANIFEST.json"])
            records = {record["path"]: record["sha256"] for record in manifest["files"]}
            self.assertEqual(set(records), payload)
            self.assertEqual(records, {name: hashlib.sha256(files[name]).hexdigest() for name in payload})
            self.assertEqual(set(files["SHA256SUMS"].decode().splitlines()),
                             {f"{digest}  {path}" for path, digest in records.items()})


if __name__ == "__main__":
    unittest.main()
