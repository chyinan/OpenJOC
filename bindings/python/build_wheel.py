"""Stage a native wheel from a *matching* local Release SDK. Never fetch code/binaries."""
import argparse
import hashlib
import json
import os
import platform
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from macos_wheel_tag import macos_wheel_tag

here = Path(__file__).resolve().parent
repo = here.parents[1]
p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--sdk", required=True, type=Path, help="extracted SDK for the build host")
p.add_argument("--out", type=Path, default=Path("dist"))
p.add_argument("--release-tag", help="stable vX.Y.Z tag on this exact native commit")
args = p.parse_args()
sdk, out = args.sdk.resolve(), args.out.resolve()
meta = json.loads((sdk / "BUILD_INFO").read_text())
if meta["package_kind"] != "sdk" or meta["c_abi"] not in {"1.7", "1.7-experimental"}:
    raise ValueError("expected OpenJOC C ABI 1.7 SDK")
if (sdk / "include/openjoc.h").read_bytes() != (repo / "crates/openjoc-capi/include/openjoc.h").read_bytes():
    raise ValueError("build the wheel against the matching SDK header")
system = {"linux": "linux", "darwin": "macos", "win32": "windows"}[sys.platform]
machine = platform.machine().lower()
machine = {"amd64": "x86_64", "aarch64": "arm64"}.get(machine, machine)
if system == "windows" and machine == "x86_64":
    machine = "x64"
if meta["platform"].lower() != f"{system}-{machine}":
    raise ValueError(f"native SDK {meta['platform']} does not match build host {system}-{machine}")
filename = {"linux": "libopenjoc_capi.so", "darwin": "libopenjoc_capi.dylib",
            "win32": "openjoc_capi.dll"}[sys.platform]
native = [s for s in (sdk / "lib" / filename, sdk / "bin" / filename) if s.is_file()]
if len(native) != 1:
    raise ValueError(f"expected one SDK runtime named {filename}")
manifest = {s.split(maxsplit=1)[1].lstrip("*"): s.split()[0]
            for s in (sdk / "SHA256SUMS").read_text().splitlines() if s.strip()}
def verify(src):
    key = src.relative_to(sdk).as_posix()
    digest = hashlib.sha256(src.read_bytes()).hexdigest()
    if manifest.get(key, manifest.get("./" + key)) != digest:
        raise ValueError(f"SDK checksum mismatch for {key}")
closure = meta["runtime_dependency_closure"]
if closure["missing"] != 0:
    raise ValueError("incomplete SDK runtime dependency closure")
other_dlls = []
for name in closure["non_system_dlls"]:
    if Path(name).name != name or "/" in name or chr(92) in name or not name.lower().endswith(".dll"):
        raise ValueError("invalid DLL name in SDK runtime closure")
    if name.lower() != filename.lower():
        other_dlls.append(sdk / "bin" / name)
for src in (*native, *other_dlls, sdk / "LICENSE", sdk / "THIRD_PARTY_NOTICES.md", sdk / "include/openjoc.h", sdk / "BUILD_INFO"):
    verify(src)

version = meta["version"] + ".dev0"
if args.release_tag:
    version = meta["version"]
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", version) or args.release_tag != "v" + version:
        raise ValueError("stable tag and SDK version do not match")
    def git_commit(ref):
        return subprocess.check_output(["git", "rev-parse", "--verify", ref + "^{commit}"], cwd=repo, text=True).strip()
    cargo = json.loads(subprocess.check_output(["cargo", "metadata", "--no-deps", "--locked", "--format-version", "1"], cwd=repo))
    versions = {x["name"]: x["version"] for x in cargo["packages"] if x["name"] in ("openjoc-cli", "openjoc-capi")}
    if (versions != dict.fromkeys(("openjoc-cli", "openjoc-capi"), version)
            or git_commit("refs/tags/" + args.release_tag) != git_commit("HEAD")
            or git_commit("HEAD") != meta["release_commit"]):
        raise ValueError("native commit, tag, checkout and Cargo version must match")

with tempfile.TemporaryDirectory() as name:
    work = Path(name)
    package = work / "openjoc"
    shutil.copytree(here / "src/openjoc", package, ignore=shutil.ignore_patterns("__pycache__"))
    (package / "_lib").mkdir()
    for lib in [*native, *other_dlls]:
        shutil.copy2(lib, package / "_lib")
    shutil.copy2(sdk / "BUILD_INFO", package / "_lib")
    for f in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
        shutil.copy2(sdk / f, work / f)
    shutil.copy2(here / "README.md", work)
    shutil.copy2(here / "wheel-setup.py", work / "setup.py")
    # Keep the pre-publication prototype visibly distinct from a release.
    (work / "pyproject.toml").write_text(f'''[build-system]
requires = ["setuptools>=77", "wheel"]
build-backend = "setuptools.build_meta"
[project]
name = "openjoc"
version = "{version}"
requires-python = ">=3.10"
dependencies = ["numpy>=1.22"]
description = "Python interface to OpenJOC's native streaming decoder"
license = "Apache-2.0"
license-files = ["LICENSE", "THIRD_PARTY_NOTICES.md"]
readme = "README.md"
[project.urls]
Repository = "https://github.com/chyinan/OpenJOC"
[tool.setuptools]
packages = ["openjoc", "openjoc._lib"]
[tool.setuptools.package-data]
openjoc = ["_lib/*"]
''', encoding="utf-8")
    env = os.environ.copy()
    env.pop("OPENJOC_NATIVE_MACOS_TAG", None)
    if system == "macos":
        # Use the SDK's verified native binary, not the architecture tags of
        # the (often universal2) CPython used to run setuptools.
        with native[0].open("rb") as runtime:
            env["OPENJOC_NATIVE_MACOS_TAG"] = macos_wheel_tag(runtime, meta["platform"])
    out.mkdir(parents=True, exist_ok=True)
    subprocess.run([sys.executable, "-m", "pip", "wheel", "--no-deps",
                    "--no-build-isolation", "--wheel-dir", str(out), str(work)], check=True, env=env)
