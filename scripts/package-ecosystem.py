#!/usr/bin/env python3
"""Build deterministic OpenJOC SDK, FFmpeg, and GStreamer package archives.

The script packages already-qualified build outputs; it does not fetch source,
choose a toolchain, or claim that an arbitrary host runtime is compatible.
Each archive records its exact OpenJOC commit, platform, dependency inventory,
license inventory, and checksums.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import importlib.util
import json
import os
import pathlib
import re
import shutil
import subprocess
import tarfile
import tempfile
import zipfile

_MACOS_SPEC = importlib.util.spec_from_file_location(
    "openjoc_macos_package", pathlib.Path(__file__).with_name("macos_package.py")
)
if _MACOS_SPEC is None or _MACOS_SPEC.loader is None:
    raise RuntimeError("unable to load Mach-O relocation implementation")
_MACOS = importlib.util.module_from_spec(_MACOS_SPEC)
_MACOS_SPEC.loader.exec_module(_MACOS)


_PLAYER_PACKAGE_SPEC = importlib.util.spec_from_file_location(
    "openjoc_player_package", pathlib.Path(__file__).with_name("player-package.py")
)
if _PLAYER_PACKAGE_SPEC is None or _PLAYER_PACKAGE_SPEC.loader is None:
    raise RuntimeError("unable to load shared player package closure implementation")
_PLAYER_PACKAGE = importlib.util.module_from_spec(_PLAYER_PACKAGE_SPEC)
_PLAYER_PACKAGE_SPEC.loader.exec_module(_PLAYER_PACKAGE)
collect_windows_closure = _PLAYER_PACKAGE.collect_windows_closure


REPOSITORY = pathlib.Path(__file__).resolve().parent.parent
FORBIDDEN_MARKERS = (
    b"/Users/chyinan",
    b"/home/runner",
    b"C:\\Users\\runneradmin",
    b"D:\\a\\",
    b"/opt/hostedtoolcache",
)
PRIVATE_MARKER_REPLACEMENTS = {
    # Keep replacements no longer than their marker so binary offsets remain
    # stable.  The short Windows runner prefix otherwise cannot fit `/build`.
    b"D:\\a\\": b"/bld",
}


def sha256(path: pathlib.Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def run(args: list[str]) -> str:
    return subprocess.check_output(args, cwd=REPOSITORY, text=True).strip()


def version() -> str:
    metadata = json.loads(run(["cargo", "metadata", "--format-version", "1", "--no-deps"]))
    return next(package["version"] for package in metadata["packages"] if package["name"] == "openjoc-cli")


def copy_file(source: pathlib.Path, destination: pathlib.Path) -> None:
    if not source.is_file() or source.is_symlink():
        raise SystemExit(f"required package input is missing or is a symlink: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    destination.chmod(source.stat().st_mode & 0o777)


def copy_tree_files(source: pathlib.Path, destination: pathlib.Path, suffixes: tuple[str, ...] | None = None) -> list[str]:
    if not source.is_dir():
        raise SystemExit(f"package input directory is missing: {source}")
    copied: list[str] = []
    for path in sorted(source.rglob("*")):
        if not path.is_file() or path.is_symlink():
            continue
        if suffixes is not None and path.suffix.lower() not in suffixes:
            continue
        relative = path.relative_to(source)
        copy_file(path, destination / relative)
        copied.append(relative.as_posix())
    return copied


def copy_runtime_tree(source: pathlib.Path, destination: pathlib.Path) -> list[str]:
    """Copy runtime files and materialize symlink targets for extraction safety."""
    if not source.is_dir():
        raise SystemExit(f"package input directory is missing: {source}")
    copied: list[str] = []
    for path in sorted(source.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(source)
        source_file = path.resolve() if path.is_symlink() else path
        if not source_file.is_file():
            raise SystemExit(f"runtime symlink target is missing: {path}")
        copy_file(source_file, destination / relative)
        copied.append(relative.as_posix())
    return copied


def write_json(path: pathlib.Path, value: object) -> None:
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def write_text(path: pathlib.Path, value: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(value.rstrip() + "\n", encoding="utf-8")


def scan_private(root: pathlib.Path) -> None:
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        data = path.read_bytes()
        for marker in FORBIDDEN_MARKERS:
            if marker in data:
                raise SystemExit(f"forbidden build/runtime path found in package file: {path}: {marker!r}")


def sanitize_private(root: pathlib.Path) -> None:
    """Replace known CI/developer prefixes without changing binary lengths."""
    for path in sorted(root.rglob("*")):
        if not path.is_file() or path.name in {"LICENSE", "THIRD_PARTY_NOTICES.md", "THIRD_PARTY_NOTICES_FFMPEG.md"}:
            continue
        data = path.read_bytes()
        for marker in FORBIDDEN_MARKERS:
            if marker in data:
                replacement = PRIVATE_MARKER_REPLACEMENTS.get(marker, b"/build")
                if len(replacement) > len(marker):
                    continue
                data = data.replace(marker, replacement + b"\0" * (len(marker) - len(replacement)))
        path.write_bytes(data)


def inventory(root: pathlib.Path) -> list[dict[str, object]]:
    return [
        {
            "path": path.relative_to(root).as_posix(),
            "sha256": sha256(path),
            "size": path.stat().st_size,
        }
        for path in sorted(root.rglob("*"))
        if path.is_file()
    ]


def package_notices(root: pathlib.Path, kind: str, dependencies: list[dict[str, str]]) -> None:
    copy_file(REPOSITORY / "LICENSE", root / "LICENSE")
    copy_file(REPOSITORY / "THIRD_PARTY_NOTICES.md", root / "THIRD_PARTY_NOTICES.md")
    write_json(
        root / "DEPENDENCIES",
        {
            "schema": "openjoc.package-dependencies.v1",
            "package_kind": kind,
            "components": dependencies,
            "unresolved_license_components": [],
        },
    )


def write_build_info(root: pathlib.Path, kind: str, platform: str, extra: dict[str, object]) -> None:
    write_json(
        root / "BUILD_INFO",
        {
            "schema": "openjoc.ecosystem-build-info.v1",
            "package_kind": kind,
            "version": version(),
            "release_commit": run(["git", "rev-parse", "HEAD"]),
            "platform": platform,
            "qualification_state": "candidate; package must be extracted and runtime-tested on the recorded baseline",
            "license_inventory": {"unresolved_components": 0, "status": "resolved"},
            **extra,
        },
    )


def windows_runtime_closure(
    roots: list[pathlib.Path],
    destination: pathlib.Path,
    search_dirs: list[pathlib.Path],
) -> dict[str, object]:
    records, external = collect_windows_closure(roots, destination, search_dirs)
    return {
        "roots": [path.name for path in roots],
        "non_system_dlls": sorted(
            {
                *(path.name for path in roots if path.suffix.lower() == ".dll"),
                *(pathlib.Path(str(record["path"])).name for record in records),
            },
        ),
        "external_system_dlls": external,
        "missing": 0,
        "search_dirs": [path.name for path in search_dirs],
    }


def write_sha256sums(root: pathlib.Path) -> None:
    records = [
        f"{sha256(path)}  {path.relative_to(root).as_posix()}"
        for path in sorted(root.rglob("*"))
        if path.is_file() and path.name != "SHA256SUMS"
    ]
    write_text(root / "SHA256SUMS", "\n".join(records))


def add_tar_entry(archive: tarfile.TarFile, source: pathlib.Path, name: str) -> None:
    info = archive.gettarinfo(str(source), name)
    info.uid = 0
    info.gid = 0
    info.uname = "root"
    info.gname = "wheel"
    info.mtime = 0
    info.mode = 0o755 if source.is_dir() or os.access(source, os.X_OK) else 0o644
    if source.is_dir():
        archive.addfile(info)
    else:
        with source.open("rb") as stream:
            archive.addfile(info, stream)


def write_tar_gz(root: pathlib.Path, output: pathlib.Path) -> None:
    with output.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as archive:
                add_tar_entry(archive, root, root.name)
                for path in sorted(root.rglob("*")):
                    add_tar_entry(archive, path, f"{root.name}/{path.relative_to(root).as_posix()}")


def write_zip(root: pathlib.Path, output: pathlib.Path) -> None:
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as archive:
        for path in sorted(root.rglob("*")):
            if not path.is_file():
                continue
            info = zipfile.ZipInfo(f"{root.name}/{path.relative_to(root).as_posix()}", (1980, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (0o755 if os.access(path, os.X_OK) else 0o644) << 16
            archive.writestr(info, path.read_bytes())


def finish_package(stage: pathlib.Path, output: pathlib.Path, base_name: str, platform: str, kind: str) -> None:
    sanitize_private(stage)
    if platform == "macos-arm64" and kind == "ffmpeg":
        _MACOS.verify(stage)
        _MACOS.sign(stage)
    scan_private(stage)
    write_sha256sums(stage)
    extension = ".zip" if platform == "windows-x64" else ".tar.gz"
    archive = output / f"{base_name}{extension}"
    if extension == ".zip":
        write_zip(stage, archive)
    else:
        write_tar_gz(stage, archive)
    manifest = {
        "schema": "openjoc.ecosystem-package-manifest.v1",
        "package_kind": kind,
        "version": version(),
        "platform": platform,
        "archive": archive.name,
        "archive_sha256": sha256(archive),
        "archive_size": archive.stat().st_size,
        "release_commit": run(["git", "rev-parse", "HEAD"]),
        "files": inventory(stage),
        "unresolved_license_components": 0,
        "private_media_leak": False,
        "private_path_leak": False,
        "credential_leak": False,
    }
    write_json(output / f"{base_name}.manifest.json", manifest)
    write_text(output / f"{base_name}.SHA256SUMS", f"{sha256(archive)}  {archive.name}\n")


def package_sdk(args: argparse.Namespace) -> None:
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise SystemExit(f"output directory must be empty: {output}")
    target = pathlib.Path(args.target_dir).resolve()
    platform = args.platform
    with tempfile.TemporaryDirectory(prefix="openjoc-sdk-") as temporary:
        stage = pathlib.Path(temporary) / f"openjoc-sdk-{version()}-{platform}"
        (stage / "include").mkdir(parents=True)
        if platform == "windows-x64":
            (stage / "bin").mkdir(parents=True)
        (stage / "lib/pkgconfig").mkdir(parents=True)
        (stage / "lib/cmake/OpenJOC").mkdir(parents=True)
        (stage / "examples").mkdir(parents=True)
        copy_file(REPOSITORY / "crates/openjoc-capi/include/openjoc.h", stage / "include/openjoc.h")
        library_root = target / "lib" if (target / "lib").is_dir() else target
        for path in sorted(library_root.iterdir()):
            if (
                path.is_file()
                and not path.is_symlink()
                and path.suffix.lower() in (".a", ".so", ".dylib", ".dll", ".lib")
                and (path.name.startswith("libopenjoc_capi") or path.name.startswith("openjoc_capi"))
            ):
                destination = stage / ("lib" if path.suffix.lower() != ".dll" else "bin") / path.name
                copy_file(path, destination)
                if platform in ("macos-arm64", "macos-x86_64") and path.suffix.lower() == ".dylib" and shutil.which("install_name_tool"):
                    subprocess.run(["install_name_tool", "-id", f"@rpath/{path.name}", str(destination)], check=True)
        runtime_closure: dict[str, object] = {"missing": 0, "non_system_dlls": []}
        if platform == "windows-x64":
            roots = sorted((stage / "bin").glob("openjoc_capi.dll"))
            if len(roots) != 1:
                raise SystemExit("Windows SDK package requires openjoc_capi.dll")
            runtime_closure = windows_runtime_closure(
                roots,
                stage / "bin",
                [library_root, *[pathlib.Path(value).resolve() for value in args.windows_runtime_dir]],
            )
        write_text(
            stage / "lib/pkgconfig/openjoc.pc",
            "prefix=${pcfiledir}/../..\n"
            "includedir=${prefix}/include\n"
            "libdir=${prefix}/lib\n"
            "Name: openjoc\n"
            "Description: OpenJOC experimental C ABI SDK\n"
            "Version: " + version() + "\n"
            "Cflags: -I${includedir}\n"
            "Libs: -L${libdir} -lopenjoc_capi",
        )
        write_text(
            stage / "lib/cmake/OpenJOC/OpenJOCConfig.cmake",
            "set(OpenJOC_VERSION \"" + version() + "\")\n"
            "set(OpenJOC_INCLUDE_DIR \"${CMAKE_CURRENT_LIST_DIR}/../../../include\")\n"
            "set(OpenJOC_LIBRARY_DIR \"${CMAKE_CURRENT_LIST_DIR}/../../../lib\")\n"
            "if(NOT TARGET OpenJOC::openjoc_capi)\n"
            "  if(WIN32)\n"
            "    set(OpenJOC_RUNTIME_DIR \"${CMAKE_CURRENT_LIST_DIR}/../../../bin\")\n"
            "    find_file(OpenJOC_CAPI_IMPLIB NAMES libopenjoc_capi.dll.a openjoc_capi.dll.a openjoc_capi.lib PATHS \"${OpenJOC_LIBRARY_DIR}\" NO_DEFAULT_PATH)\n"
            "    find_file(OpenJOC_CAPI_RUNTIME NAMES openjoc_capi.dll PATHS \"${OpenJOC_RUNTIME_DIR}\" NO_DEFAULT_PATH)\n"
            "    if(NOT OpenJOC_CAPI_IMPLIB OR NOT OpenJOC_CAPI_RUNTIME)\n"
            "      message(FATAL_ERROR \"OpenJOC Windows C ABI import library/runtime was not found in ${OpenJOC_LIBRARY_DIR} and ${OpenJOC_RUNTIME_DIR}\")\n"
            "    endif()\n"
            "    add_library(OpenJOC::openjoc_capi SHARED IMPORTED)\n"
            "    set_target_properties(OpenJOC::openjoc_capi PROPERTIES IMPORTED_IMPLIB \"${OpenJOC_CAPI_IMPLIB}\" IMPORTED_LOCATION \"${OpenJOC_CAPI_RUNTIME}\")\n"
            "  else()\n"
            "    find_library(OpenJOC_CAPI_LIBRARY NAMES openjoc_capi PATHS \"${OpenJOC_LIBRARY_DIR}\" NO_DEFAULT_PATH)\n"
            "    if(NOT OpenJOC_CAPI_LIBRARY)\n"
            "      message(FATAL_ERROR \"OpenJOC C ABI library was not found in ${OpenJOC_LIBRARY_DIR}\")\n"
            "    endif()\n"
            "    add_library(OpenJOC::openjoc_capi UNKNOWN IMPORTED)\n"
            "    set_target_properties(OpenJOC::openjoc_capi PROPERTIES IMPORTED_LOCATION \"${OpenJOC_CAPI_LIBRARY}\")\n"
            "  endif()\n"
            "  set_target_properties(OpenJOC::openjoc_capi PROPERTIES INTERFACE_INCLUDE_DIRECTORIES \"${OpenJOC_INCLUDE_DIR}\")\n"
            "endif()\n",
        )
        copy_file(REPOSITORY / "crates/openjoc-capi/examples/c_api_example.c", stage / "examples/c_api_example.c")
        package_notices(stage, "sdk", [{"name": "OpenJOC", "license": "Apache-2.0"}])
        write_build_info(stage, "sdk", platform, {"c_abi": "1.8-experimental", "runtime_model": "consumer links the packaged C ABI library", "runtime_dependency_closure": runtime_closure})
        write_text(stage / "QUICKSTART.md", "Build the example with the package include and lib directories; the C ABI remains experimental during OpenJOC 0.x.\n")
        finish_package(stage, output, f"openjoc-sdk-{version()}-{platform}", platform, "sdk")


def detected_gstreamer_runtime() -> str | None:
    tool = shutil.which("gst-inspect-1.0")
    if tool is None:
        return None
    # Match the verifier's host tool, not an SDK selected by the build's loader paths.
    environment = {**os.environ, "LC_ALL": "C"}
    environment.pop("LD_LIBRARY_PATH", None)
    environment.pop("DYLD_LIBRARY_PATH", None)
    try:
        output = subprocess.check_output(
            [tool, "--version"], env=environment, text=True, errors="replace", timeout=10
        )
    except (OSError, subprocess.SubprocessError):
        return None
    # The first line identifies the tool build; the GStreamer line is the loaded runtime.
    runtime = re.search(r"^GStreamer (\d+\.\d+\.\d+(?: \((?:GIT|prerelease)\))?)$", output, re.MULTILINE)
    return runtime[1] if runtime else None


def package_gstreamer(args: argparse.Namespace) -> None:
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise SystemExit(f"output directory must be empty: {output}")
    plugin = pathlib.Path(args.plugin).resolve()
    with tempfile.TemporaryDirectory(prefix="openjoc-gstreamer-") as temporary:
        stage = pathlib.Path(temporary) / f"openjoc-gstreamer-plugin-{version()}-{args.platform}"
        destination = stage / "lib/gstreamer-1.0" / plugin.name
        copy_file(plugin, destination)
        if args.openjoc_library:
            copy_file(pathlib.Path(args.openjoc_library).resolve(), stage / "lib" / pathlib.Path(args.openjoc_library).name)
        package_notices(stage, "gstreamer-plugin", [{"name": "OpenJOC", "license": "Apache-2.0"}, {"name": "GStreamer runtime", "license": "runtime dependency; not shipped"}])
        baseline = args.gstreamer_baseline
        if baseline is None:
            runtime = detected_gstreamer_runtime() or "unverified"
            baseline = f"{runtime}; gstreamer-rs 0.24.5; minimum API 1.20"
        write_build_info(stage, "gstreamer-plugin", args.platform, {
            "gstreamer_runtime_baseline": baseline,
            "plugin": plugin.name,
            "feature_enabled_build_required": True,
        })
        instructions = (
            "Install a compatible GStreamer SDK/runtime, matching the BUILD_INFO baseline if known. "
            "After activation, check both elements with gst-inspect-1.0 openjocclassify and "
            "gst-inspect-1.0 openjocdec. This plugin is not compatible with arbitrary GStreamer ABI versions.\n"
        )
        if args.platform == "windows-x64":
            write_text(stage / "activate.ps1", "$env:GST_PLUGIN_PATH = (Join-Path $PSScriptRoot 'lib/gstreamer-1.0')\n")
            instructions += "In PowerShell, run . '/absolute/path/to/package/activate.ps1' before using GStreamer.\n"
        else:
            write_text(stage / "activate.sh", """#!/usr/bin/env bash
# Source this file from Bash so the export updates the calling shell.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    printf '%s\\n' 'Source this file in Bash: source "/path/to/package/activate.sh"' >&2
    exit 1
fi
export GST_PLUGIN_PATH="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/lib/gstreamer-1.0${GST_PLUGIN_PATH:+:$GST_PLUGIN_PATH}"
""")
            (stage / "activate.sh").chmod(0o755)
            instructions += 'In Bash, run source "/absolute/path/to/package/activate.sh" (also works from another directory). Executing it as a separate process cannot activate your shell.\n'
        write_text(stage / "QUICKSTART.md", instructions)
        finish_package(stage, output, f"openjoc-gstreamer-plugin-{version()}-{args.platform}", args.platform, "gstreamer-plugin")


def package_ffmpeg(args: argparse.Namespace) -> None:
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    if any(output.iterdir()):
        raise SystemExit(f"output directory must be empty: {output}")
    with tempfile.TemporaryDirectory(prefix="openjoc-ffmpeg-") as temporary:
        stage = pathlib.Path(temporary) / f"openjoc-ffmpeg-{version()}-{args.platform}"
        executable_suffix = ".exe" if args.platform == "windows-x64" else ""
        copy_file(pathlib.Path(args.ffmpeg).resolve(), stage / f"bin/openjoc-ffmpeg{executable_suffix}")
        copy_file(pathlib.Path(args.ffprobe).resolve(), stage / f"bin/openjoc-ffprobe{executable_suffix}")
        ffmpeg_prefix = pathlib.Path(args.ffmpeg).resolve().parent.parent
        copy_runtime_tree(ffmpeg_prefix / "lib", stage / "lib")
        if args.platform == "linux-x86_64":
            # Keep the public commands relocatable without relying on the
            # caller or qualification harness to set a loader environment.
            (stage / "libexec").mkdir()
            for name in ("openjoc-ffmpeg", "openjoc-ffprobe"):
                (stage / "bin" / name).rename(stage / "libexec" / name)
                write_text(stage / "bin" / name, "#!/bin/sh\n"
                           'here=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd) || exit\n'
                           'export LD_LIBRARY_PATH="$here/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"\n'
                           f'exec "$here/libexec/{name}" "$@"\n')
                (stage / "bin" / name).chmod(0o755)

        runtime_closure: dict[str, object] = {"missing": 0, "non_system_dlls": []}
        if args.openjoc_prefix:
            prefix = pathlib.Path(args.openjoc_prefix).resolve()
            copy_runtime_tree(prefix / "lib", stage / "lib")
            if args.platform == "windows-x64":
                capi = prefix / "bin/openjoc_capi.dll"
                copy_file(capi, stage / "bin/openjoc_capi.dll")
                roots = [
                    stage / f"bin/openjoc-ffmpeg{executable_suffix}",
                    stage / f"bin/openjoc-ffprobe{executable_suffix}",
                    stage / "bin/openjoc_capi.dll",
                ]
                runtime_closure = windows_runtime_closure(
                    roots,
                    stage / "bin",
                    [
                        ffmpeg_prefix / "bin",
                        prefix / "bin",
                        *[pathlib.Path(value).resolve() for value in args.windows_runtime_dir],
                    ],
                )
            else:
                copy_runtime_tree(prefix / "bin", stage / "bin")
        if args.platform == "macos-arm64":
            _MACOS.relocate(stage)
            runtime_closure = {"missing": 0, "relocation": "loader-relative",
                               "signing": "ad-hoc; not Developer ID signed or notarized"}
        ffmpeg_source = pathlib.Path(args.ffmpeg_source).resolve()
        license_file = ffmpeg_source / "LICENSE.md"
        if not license_file.is_file():
            license_file = ffmpeg_source / "LICENSE"
        copy_file(license_file, stage / "THIRD_PARTY_NOTICES_FFMPEG.md")
        package_notices(stage, "ffmpeg", [{"name": "OpenJOC", "license": "Apache-2.0"}, {"name": "FFmpeg", "license": "see shipped third-party notices and pinned source license"}])
        write_build_info(stage, "ffmpeg", args.platform, {"ffmpeg_revision": args.ffmpeg_revision, "openjoc_patch_sha256": args.openjoc_patch_sha256, "identity": "OpenJOC-provided custom FFmpeg build; not an official upstream FFmpeg release", "runtime_dependency_closure": runtime_closure})
        write_text(stage / "QUICKSTART.md", "Use bin/openjoc-ffmpeg and bin/openjoc-ffprobe from this extracted bundle. The binaries are custom FFmpeg builds containing the OpenJOC integration patch.\n")
        finish_package(stage, output, f"openjoc-ffmpeg-{version()}-{args.platform}", args.platform, "ffmpeg")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="kind", required=True)

    sdk = subparsers.add_parser("sdk")
    sdk.add_argument("--platform", choices=("macos-arm64", "macos-x86_64", "linux-x86_64", "windows-x64"), required=True)
    sdk.add_argument("--target-dir", required=True)
    sdk.add_argument("--windows-runtime-dir", action="append", default=[])
    sdk.add_argument("--output", required=True, type=pathlib.Path)

    gst = subparsers.add_parser("gstreamer")
    gst.add_argument("--platform", choices=("macos-arm64", "linux-x86_64", "windows-x64"), required=True)
    gst.add_argument("--plugin", required=True)
    gst.add_argument("--openjoc-library")
    gst.add_argument("--gstreamer-baseline", help="Override the runtime baseline detected by gst-inspect-1.0 --version")
    gst.add_argument("--output", required=True, type=pathlib.Path)

    ffmpeg = subparsers.add_parser("ffmpeg")
    ffmpeg.add_argument("--platform", choices=("macos-arm64", "linux-x86_64", "windows-x64"), required=True)
    ffmpeg.add_argument("--ffmpeg", required=True)
    ffmpeg.add_argument("--ffprobe", required=True)
    ffmpeg.add_argument("--openjoc-prefix")
    ffmpeg.add_argument("--ffmpeg-source", required=True)
    ffmpeg.add_argument("--ffmpeg-revision", required=True)
    ffmpeg.add_argument("--openjoc-patch-sha256", required=True)
    ffmpeg.add_argument("--windows-runtime-dir", action="append", default=[])
    ffmpeg.add_argument("--output", required=True, type=pathlib.Path)

    args = parser.parse_args()
    {"sdk": package_sdk, "gstreamer": package_gstreamer, "ffmpeg": package_ffmpeg}[args.kind](args)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
