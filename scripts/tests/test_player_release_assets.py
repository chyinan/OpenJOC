from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
PLAYER_MANIFEST = ROOT / "packaging" / "player" / "PLAYER_PACKAGE_MANIFEST.json"
PLAYER_WORKFLOW = ROOT / ".github" / "workflows" / "player-packaging.yml"


class PlayerReleaseAssetTests(unittest.TestCase):
    def test_player_manifest_uses_project_release_version_in_all_archive_names(self) -> None:
        cargo_text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        cargo_version = next(
            line.split('"', 2)[1]
            for line in cargo_text.splitlines()
            if line.startswith('version = "')
        )
        manifest = json.loads(PLAYER_MANIFEST.read_text(encoding="utf-8"))

        self.assertEqual(manifest["openjoc"]["version"], cargo_version)
        for platform in manifest["platforms"].values():
            self.assertIn(f"openjoc-mpv-{cargo_version}-", platform["archive"])
            self.assertIn(f"openjoc-mpv-{cargo_version}-", platform["development_archive"])

    def test_windows_fixture_environment_installs_cmp_provider(self) -> None:
        workflow = PLAYER_WORKFLOW.read_text(encoding="utf-8")

        self.assertIn("            diffutils\n", workflow)

    def test_windows_player_uses_one_native_ucrt_runtime_and_retains_qualification(self) -> None:
        windows = PLAYER_WORKFLOW.read_text(encoding="utf-8").split("  windows-x64:", 1)[1]
        build = (ROOT / "scripts/build-openjoc-player-windows.sh").read_text(encoding="utf-8")
        self.assertIn("msystem: UCRT64", windows)
        for package in (
            "toolchain", "rust", "ffmpeg", "libass", "libplacebo", "lcms2",
            "luajit", "gstreamer", "gst-plugins-base", "SDL2", "vulkan-loader",
        ):
            self.assertIn(f"            mingw-w64-ucrt-x86_64-{package}\n", windows)
        # The official repository installation retains pacman's package signature
        # verification; obsolete archived -U installs and their custom config
        # no longer have a role in this workflow.
        for obsolete in ("msystem: MINGW64", "mingw-w64-x86_64-", "/mingw64/",
                         "pacman --config", "SigLevel", "pacman-key --init",
                         ".pkg.tar.zst", "rustup target add", "/.cargo/bin"):
            self.assertNotIn(obsolete, windows)
        for obsolete in ("rustup target add", "/mingw64/lib/pkgconfig", "/mingw64/bin"):
            self.assertNotIn(obsolete, build)
        stages = [
            "Verify the native UCRT64 build surface",
            "luajit -e",
            "pkg-config --modversion luajit gstreamer-1.0 gstreamer-base-1.0 gstreamer-audio-1.0",
            "luajit integrations/mpv/test-openjoc-settings.lua",
            "luajit integrations/mpv/test-openjoc-settings-io.lua",
            "scripts/build-openjoc-player-windows.sh",
            "scripts/generate-player-fixtures.sh",
            "Build and package the Windows ecosystem artifacts",
            "scripts/qualify-player-package.py",
        ]
        positions = [windows.index(stage) for stage in stages]
        self.assertEqual(positions, sorted(positions))
        self.assertIn('assert(jit.os == "Windows" and jit.arch == "x64")', windows)
        self.assertIn("OpenJOC Settings 日本語", windows)
        self.assertIn('pacman -Q >', windows)
        self.assertIn('CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER: x86_64-w64-mingw32-gcc', windows)
        self.assertIn('--windows-runtime-dir "$MINGW_PREFIX/bin"', windows)
        self.assertIn('--search-dir "$MINGW_PREFIX/bin"', build)
        self.assertIn('--run-smoke --missing-dependency-smoke', build)

    @unittest.skipIf(os.name == "nt", "POSIX command doubles run on Unix runners")
    def test_windows_toolchain_preflight_fails_closed(self) -> None:
        # Run the real build entry point's preflight block with command doubles.
        # This checks rejection before compilation, not Windows ABI execution.
        build = (ROOT / "scripts/build-openjoc-player-windows.sh").read_text(encoding="utf-8")
        start = build.index("[[ ${MSYSTEM:-} == UCRT64")
        end = build.index("for command in git make python3", start)
        preflight = build[start:end]
        if shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        doubles = """
set -euo pipefail
command() {
    [[ "$1" == -v ]]
    if [[ "$2" == "$BAD_TOOL" ]]; then
        printf '/mingw64/bin/%s\n' "$2"
    else
        printf '/ucrt64/bin/%s\n' "$2"
    fi
}
pacman() { printf '%s\n' "$PACKAGE_OWNER"; }
rustc() { printf '%s\n' "$RUST_SYSROOT"; }
cygpath() { printf '%s\n' "$2"; }
"""
        valid = {
            **os.environ, "MSYSTEM": "UCRT64", "MINGW_PREFIX": "/ucrt64",
            "BAD_TOOL": "", "PACKAGE_OWNER": "mingw-w64-ucrt-x86_64-rust",
            "RUST_SYSROOT": "/ucrt64",
        }
        for override, message in (
            ({}, ""),
            ({"RUST_SYSROOT": "/UCRT64"}, ""),
            ({"MSYSTEM": "MINGW64"}, "requires the MSYS2 UCRT64 environment"),
            ({"MINGW_PREFIX": "/mingw64"}, "requires the MSYS2 UCRT64 environment"),
            ({"BAD_TOOL": "cargo"}, "requires a native UCRT64 cargo"),
            ({"PACKAGE_OWNER": "mingw-w64-x86_64-rust"}, "Install the MSYS2 native"),
            ({"RUST_SYSROOT": "/runner/rustup"}, "Rust sysroot is outside UCRT64"),
            ({"RUST_SYSROOT": "/ucrt64/other"}, "Rust sysroot is outside UCRT64"),
        ):
            with self.subTest(override=override):
                result = subprocess.run(
                    ["bash", "-c", doubles + preflight], text=True, capture_output=True,
                    env={**valid, **override},
                )
                self.assertEqual(result.returncode, 1 if message else 0, result.stderr)
                self.assertIn(message, result.stderr)

    @unittest.skipIf(os.name == "nt", "POSIX PE import command doubles run on Unix runners")
    def test_windows_built_pe_crt_audit_fails_closed(self) -> None:
        build = (ROOT / "scripts/build-openjoc-player-windows.sh").read_text(encoding="utf-8")
        start = build.index('for image in "$openjoc_prefix/bin/openjoc_capi.dll"')
        end = build.index('cp "$openjoc_prefix/bin/openjoc_capi.dll"', start)
        audit = build[start:end]
        if shutil.which("bash") is None:
            self.skipTest("bash is unavailable")
        with tempfile.TemporaryDirectory() as temporary_name:
            temporary = Path(temporary_name) / "UCRT audio package 日本語"
            for relative in ("openjoc/bin/openjoc_capi.dll", "ffmpeg/bin/ffmpeg.exe",
                             "ffmpeg/bin/avcodec-63.dll", "mpv/usr/bin/mpv.exe", "mpv/usr/bin/mpv.com"):
                path = temporary / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.touch()
            doubles = """
set -euo pipefail
objdump() {
    printf 'DLL Name: KERNEL32.dll\n'
    case "${2##*/}" in
        "$WRONG_IMAGE") printf 'DLL Name: msvcrt.dll\n' ;;
        "$MISSING_CRT"|mpv.com) ;;
        *) printf 'DLL Name: api-ms-win-crt-runtime-l1-1-0.dll\n' ;;
    esac
}
"""
            valid = {
                **os.environ, "openjoc_prefix": str(temporary / "openjoc"),
                "ffmpeg_prefix": str(temporary / "ffmpeg"), "mpv_prefix": str(temporary / "mpv"),
                "WRONG_IMAGE": "", "MISSING_CRT": "",
            }
            for override, message in (
                ({}, ""),
                ({"WRONG_IMAGE": "openjoc_capi.dll"}, "legacy MSVCRT direct import"),
                ({"WRONG_IMAGE": "avcodec-63.dll"}, "legacy MSVCRT direct import"),
                ({"WRONG_IMAGE": "mpv.com"}, "legacy MSVCRT direct import"),
                ({"MISSING_CRT": "openjoc_capi.dll"}, "expected UCRT import"),
            ):
                with self.subTest(override=override):
                    result = subprocess.run(
                        ["bash", "-c", doubles + audit], text=True, capture_output=True,
                        env={**valid, **override},
                    )
                    self.assertEqual(result.returncode, 1 if override else 0, result.stderr)
                    self.assertIn(message, result.stderr)

    def test_player_harness_preserves_executable_paths_with_spaces_and_unicode(self) -> None:
        if os.name == "nt":
            self.skipTest("POSIX fake executable smoke is covered on Unix runners")
        shell = shutil.which("sh")
        if shell is None:
            self.skipTest("POSIX shell is unavailable")

        with tempfile.TemporaryDirectory(prefix="openjoc-harness-test-") as temporary_name:
            temporary = Path(temporary_name)
            package_root = temporary / "OpenJOC harness with spaces — 日本語"
            fixtures = package_root / "fixtures with spaces — 日本語"
            fixtures.mkdir(parents=True)
            for name in ("joc.single.ec3", "joc.multi.ec3", "joc.mp4", "ordinary.eac3"):
                (fixtures / name).touch()

            fake_mpv = package_root / "fake mpv executable"
            fake_mpv.write_text(
                "#!/bin/sh\n"
                'printf \'%s\\n\' "$*" >> "$VERIFY_TEST_LOG"\n'
                'if [ "$1" = "--no-config" ] && [ "$2" = "--ad=help" ]; then\n'
                "  printf 'libopenjoc (eac3)\\neac3 - test\\n'\n"
                "  exit 0\n"
                "fi\n"
                "exit 91\n",
                encoding="utf-8",
            )
            fake_mpv.chmod(0o755)
            call_log = temporary / "fake-mpv-calls.log"
            env = dict(os.environ, VERIFY_TEST_LOG=str(call_log))
            result = subprocess.run(
                [shell, str(ROOT / "integrations/mpv/verify-player.sh"), str(fake_mpv), str(fixtures)],
                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                text=True, encoding="utf-8", errors="replace", check=False,
            )

            self.assertEqual(result.returncode, 91, result.stdout)
            calls = call_log.read_text(encoding="utf-8").splitlines()
            self.assertGreaterEqual(len(calls), 2)
            self.assertEqual(calls[0], "--no-config --ad=help")
            self.assertTrue(calls[1].startswith(str(fixtures / "ordinary.eac3")))

if __name__ == "__main__":
    unittest.main()
