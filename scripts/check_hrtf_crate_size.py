"""Check published HRTF crate archives and restore their original bytes."""

from __future__ import annotations

import hashlib
import os
import subprocess
import tarfile
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LIMIT = 10 * 1024 * 1024
ASSETS = {
    "openjoc-hrtf-sadie-ii-d1-ku100": (
        "sadie-ii-d1-ku100.ojhrtf",
        "78d048a68f84d34051578c262e401e35baa0e718901f85349afe0232f985d4df",
    ),
    "openjoc-hrtf-sadie-ii-d2-kemar": (
        "sadie-ii-d2-kemar.ojhrtf",
        "b2f42ca2ce9ef2dfa7e3eff263543c4f306d0ac95bd684cf5ca344c88d6bd461",
    ),
}


def main() -> None:
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    package_dir = target / "package"
    for name, (filename, digest) in ASSETS.items():
        archives = sorted(package_dir.glob(f"{name}-*.crate"))
        if len(archives) != 1:
            raise SystemExit(f"expected one {name} archive, found {archives}")
        archive = archives[0]
        size = archive.stat().st_size
        print(f"{archive.name}: {size} bytes")
        if size >= LIMIT:
            raise SystemExit(f"{archive.name} is {size} bytes, at or above the 10 MiB crate limit")
        with tempfile.TemporaryDirectory() as temporary, tarfile.open(archive) as handle:
            if any(member.name.endswith(".ojhrtf") for member in handle.getmembers()):
                raise SystemExit(f"{archive.name} still contains an .ojhrtf file")
            member = next(
                item for item in handle.getmembers() if item.name.endswith("/assets/distribution.bin")
            )
            handle.extract(member, temporary, filter="data")
            packed = Path(temporary) / member.name
            restored = Path(temporary) / filename
            subprocess.run(
                [
                    "cargo", "run", "-p", "openjoc-hrtf-distribution", "--offline", "--quiet",
                    "--bin", "pack-hrtf-distribution", "--", "restore", str(packed), str(restored),
                ],
                cwd=ROOT,
                check=True,
            )
            data = restored.read_bytes()
        original = (ROOT / "crates" / "openjoc-sofa" / "assets" / filename).read_bytes()
        if data != original:
            raise SystemExit(f"{filename} restored from {archive.name} differs from the repository file")
        if hashlib.sha256(data).hexdigest() != digest:
            raise SystemExit(f"{filename} SHA-256 does not match the registered digest")
    sofa = sorted(package_dir.glob("openjoc-sofa-*.crate"))
    if len(sofa) != 1:
        raise SystemExit(f"expected one openjoc-sofa archive, found {sofa}")
    with tarfile.open(sofa[0]) as handle:
        packed = [member.name for member in handle.getmembers() if member.name.endswith(".ojhrtf")]
    if packed:
        raise SystemExit(f"openjoc-sofa archive still contains {packed}")
    print(f"{sofa[0].name}: {sofa[0].stat().st_size} bytes, original HRTF files excluded")


if __name__ == "__main__":
    main()
