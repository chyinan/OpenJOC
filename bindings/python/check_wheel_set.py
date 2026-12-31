"""Structural validation on the read-only runner, before the isolated OIDC job."""
import email
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from zipfile import ZipFile

from packaging.utils import parse_wheel_filename
from packaging.tags import parse_tag

from macos_wheel_tag import macos_wheel_tag

PLATFORMS = {
    "linux-x86_64": r"manylinux_2_28_x86_64",
    "windows-x64": r"win_amd64",
    "macos-arm64": r"macosx_[0-9]+_[0-9]+_arm64",
    "macos-x86_64": r"macosx_[0-9]+_[0-9]+_x86_64",
}

def verify(directory, version, source, release_tag):
    from packaging.version import Version
    expected = version if release_tag else version + ".dev0"
    if release_tag and release_tag != "v" + version:
        raise ValueError("release tag differs from Cargo workspace version")
    seen = set()
    for whl in Path(directory).iterdir():
        name, v, build, tags = parse_wheel_filename(whl.name)
        with ZipFile(whl) as z:
            members = z.namelist()
            info = json.loads(z.read("openjoc/_lib/BUILD_INFO"))
            platform = info["platform"]
            if (name != "openjoc" or v != Version(expected) or build or platform in seen
                    or info["version"] != version or info["release_commit"] != source
                    or info["package_kind"] != "sdk" or info["runtime_dependency_closure"]["missing"] != 0
                    or platform not in PLATFORMS):
                raise ValueError(f"unexpected wheel name/version/provenance: {whl.name}")
            # Reject any falsely broad alternate tag; compatible manylinux aliases can be
            # explicitly added in the future if the platform contract changes.
            if not all(t.interpreter == "py3" and t.abi == "none" and
                       re.fullmatch(PLATFORMS[platform], t.platform) for t in tags):
                raise ValueError(f"unexpected platform tags: {tags}")
            prefix = f"openjoc-{expected}.dist-info/"
            wheel_md = email.message_from_bytes(z.read(prefix + "WHEEL"))
            md = email.message_from_bytes(z.read(prefix + "METADATA"))
            inner_tags = {t for s in wheel_md.get_all("Tag", []) for t in parse_tag(s)}
            if (md["Name"] != name or md["Version"] != expected or tags != inner_tags
                    or wheel_md["Root-Is-Purelib"].lower() != "false"):
                raise ValueError("wheel metadata does not match filename")
            for file in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
                if prefix + "licenses/" + file not in members:
                    raise ValueError(f"wheel missing {file}")
            runtime = {"windows-x64": "openjoc_capi.dll", "linux-x86_64": "libopenjoc_capi.so"}.get(platform, "libopenjoc_capi.dylib")
            payload = "openjoc/_lib/" + runtime
            if payload not in members or z.getinfo(payload).file_size == 0:
                raise ValueError(f"wheel missing native runtime: {runtime}")
            if platform.startswith("macos-"):
                with z.open(payload) as dylib:
                    native_tag = macos_wheel_tag(dylib, platform)
                if {t.platform for t in tags} != {native_tag}:
                    raise ValueError(f"wheel tag does not match Mach-O deployment target: {native_tag}")
            seen.add(platform)
    if seen != set(PLATFORMS):
        raise ValueError(f"missing platforms: {set(PLATFORMS) - seen}")

if __name__ == "__main__":
    import tomllib
    repo = Path(__file__).resolve().parents[2]
    version = tomllib.loads((repo / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    source = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=repo, text=True).strip()
    verify(sys.argv[1], version, source, os.environ.get("OPENJOC_PYPI_RELEASE_TAG", ""))
