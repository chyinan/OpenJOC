# SPDX-FileCopyrightText: 2026 OpenJOC contributors
# SPDX-License-Identifier: Apache-2.0

"""Verify release archives and select missing crates before requesting OIDC."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
from urllib.request import Request, urlopen


# This is the public crates.io distribution, not every package in the workspace.
CRATES = (
    "openjoc-adm", "openjoc-api", "openjoc-bitio", "openjoc-cli", "openjoc-container",
    "openjoc-eac3", "openjoc-emdf", "openjoc-ffmpeg", "openjoc-hrtf-distribution",
    "openjoc-hrtf-sadie-ii-d1-ku100", "openjoc-hrtf-sadie-ii-d2-kemar",
    "openjoc-inspect", "openjoc-joc", "openjoc-oamd", "openjoc-qmf", "openjoc-render",
    "openjoc-render-scene", "openjoc-scene", "openjoc-sofa", "openjoc-wave",
)


def release_version(tag: str, metadata: dict) -> str:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise SystemExit(f"not a stable release tag: {tag!r}")
    version = tag[1:]
    packages = {p["name"]: p for p in metadata["packages"]}
    for name in CRATES:
        package = packages.get(name)
        if not package or package["version"] != version:
            raise SystemExit(f"expected {name} {version} in the workspace")
        if package["publish"] is not None and "crates-io" not in package["publish"]:
            raise SystemExit(f"{name} does not allow publication to crates.io")
        for dep in package["dependencies"]:
            if dep.get("path") and dep["kind"] != "dev" and dep["name"] not in CRATES:
                raise SystemExit(f"{name}: unlisted path dependency {dep['name']}")
    return version


def needs_upload(name: str, version: str, archive: Path) -> bool:
    request = Request(
        f"https://index.crates.io/{name[:2]}/{name[2:4]}/{name}",
        headers={"User-Agent": "OpenJOC release (https://github.com/chyinan/OpenJOC)"},
    )
    with urlopen(request, timeout=30) as response:
        entries = [json.loads(line) for line in response]
    if not entries or any(row["name"] != name for row in entries):
        raise SystemExit(f"unexpected crates.io index for {name}")
    for row in entries:
        if row["vers"] == version:
            if row["yanked"] or row["cksum"] != hashlib.sha256(archive.read_bytes()).hexdigest():
                raise SystemExit(f"{name} {version} is yanked or differs from the release archive")
            print(f"Already published: {name} {version} (identical SHA-256)")
            return False
    return True


def main() -> None:
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--no-deps"]
    ))
    version = release_version(os.environ["GITHUB_REF_NAME"], metadata)
    args = [arg for name in CRATES for arg in ("-p", name)]
    subprocess.run(["cargo", "package", "--locked", "--registry", "crates-io", *args], check=True)
    directory = Path(metadata["target_directory"]) / "package"
    pending = [
        name for name in CRATES if needs_upload(name, version, directory / f"{name}-{version}.crate")
    ]
    print(f"Pending: {', '.join(pending) or 'none'}")
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        print("args=" + " ".join(f"-p {name}" for name in pending), file=output)


if __name__ == "__main__":
    main()
