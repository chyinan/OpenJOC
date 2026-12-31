"""Use synthetic wheel envelopes for release gate tests; never publish them."""
from io import BytesIO
import json
import struct
from pathlib import Path
import sys
import tempfile
import unittest
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from check_wheel_set import verify
from macos_wheel_tag import macos_wheel_tag

SPECS = [("win_amd64","windows-x64","openjoc_capi.dll"),
         ("manylinux_2_28_x86_64","linux-x86_64","libopenjoc_capi.so"),
         ("macosx_12_0_arm64","macos-arm64","libopenjoc_capi.dylib"),
         ("macosx_12_0_x86_64","macos-x86_64","libopenjoc_capi.dylib")]

def macho(platform, minimum=12 << 16, *, target=1):
    cpu, subtype = (0x0100000C, 0) if platform == "macos-arm64" else (0x01000007, 3)
    # Rust ARM64 SDK uses LC_BUILD_VERSION; Intel can use the legacy command.
    command = (struct.pack("<6I", 0x32, 24, target, minimum, 0, 0) if platform == "macos-arm64"
               else struct.pack("<4I", 0x24, 16, minimum, 0))
    return struct.pack("<8I", 0xFEEDFACF, cpu, subtype, 6, 1, len(command), 0, 0) + command


class MacosTag(unittest.TestCase):
    def test_architecture_and_minimum(self):
        self.assertEqual(macos_wheel_tag(BytesIO(macho("macos-arm64", 11 << 16)), "macos-arm64"),
                         "macosx_11_0_arm64")
        self.assertEqual(macos_wheel_tag(BytesIO(macho("macos-x86_64", (10 << 16) | (12 << 8))), "macos-x86_64"),
                         "macosx_10_12_x86_64")

    def test_reject_wrong_or_ambiguous_native(self):
        for payload in (
            macho("macos-x86_64"),
            macho("macos-arm64", target=2),  # not macOS
            macho("macos-arm64")[:40],
            struct.pack("<I", 0xCAFEBABE) + bytes(28),  # fat
            macho("macos-arm64", (12 << 16) | (1 << 8)),  # unrepresentable floor
        ):
            with self.subTest(payload=payload), self.assertRaises(ValueError):
                macos_wheel_tag(BytesIO(payload), "macos-arm64")


class SetValidation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def write(self, version, *, badsha=False, tag=None, wrong_arch=False):
        for plat, native, lib in SPECS:
            if native == "macos-arm64" and tag:
                plat = tag
            filename = self.root / f"openjoc-{version}-py3-none-{plat}.whl"
            with ZipFile(filename, "w") as z:
                base = f"openjoc-{version}.dist-info/"
                z.writestr(base+"WHEEL", f"Tag: py3-none-{plat}\nRoot-Is-Purelib: false\n")
                z.writestr(base+"METADATA", f"Name: openjoc\nVersion: {version}\n")
                for lic in ("LICENSE","THIRD_PARTY_NOTICES.md"):
                    z.writestr(base+"licenses/"+lic, "test-only")
                binary = b"test-only"
                if native.startswith("macos-"):
                    binary = macho("macos-x86_64" if wrong_arch and native == "macos-arm64" else native)
                z.writestr("openjoc/_lib/"+lib, binary)
                z.writestr("openjoc/_lib/BUILD_INFO", json.dumps(dict(
                    platform=native, version="1.2.3", release_commit="y" if badsha else "x",
                    package_kind="sdk", runtime_dependency_closure={"missing":0})))

    def test_release(self):
        self.write("1.2.3")
        verify(self.root,"1.2.3","x","v1.2.3")
        with self.assertRaises(ValueError): verify(self.root,"1.2.3","x","v1.2.4")

    def test_missing(self):
        self.write("1.2.3.dev0")
        verify(self.root,"1.2.3","x","")
        next(self.root.glob("*arm64.whl")).unlink()
        with self.assertRaises(ValueError): verify(self.root,"1.2.3","x","")

    def test_wrong_native_and_candidate_release(self):
        self.write("1.2.3.dev0", badsha=True)
        with self.assertRaises(ValueError): verify(self.root,"1.2.3","x","")
        with self.assertRaises(ValueError): verify(self.root,"1.2.3","y","v1.2.3")

    def test_mac_tags_must_match_native_binary(self):
        for tag in ("macosx_12_0_universal2", "macosx_11_0_arm64", "macosx_13_0_arm64"):
            self.write("1.2.3", tag=tag)
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                verify(self.root, "1.2.3", "x", "v1.2.3")
            for path in self.root.iterdir():
                path.unlink()
        self.write("1.2.3", wrong_arch=True)
        with self.assertRaises(ValueError):
            verify(self.root, "1.2.3", "x", "v1.2.3")
