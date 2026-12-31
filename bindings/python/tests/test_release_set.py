"""Use synthetic wheel envelopes for release gate tests; never publish them."""
import json
from pathlib import Path
import sys
import tempfile
import unittest
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from check_wheel_set import verify

SPECS = [("win_amd64","windows-x64","openjoc_capi.dll"),
         ("manylinux_2_28_x86_64","linux-x86_64","libopenjoc_capi.so"),
         ("macosx_12_0_arm64","macos-arm64","libopenjoc_capi.dylib"),
         ("macosx_12_0_x86_64","macos-x86_64","libopenjoc_capi.dylib")]

class SetValidation(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def write(self, version, *, badsha=False):
        for plat, native, lib in SPECS:
            filename = self.root / f"openjoc-{version}-py3-none-{plat}.whl"
            with ZipFile(filename, "w") as z:
                base = f"openjoc-{version}.dist-info/"
                z.writestr(base+"WHEEL", f"Tag: py3-none-{plat}\nRoot-Is-Purelib: false\n")
                z.writestr(base+"METADATA", f"Name: openjoc\nVersion: {version}\n")
                for lic in ("LICENSE","THIRD_PARTY_NOTICES.md"):
                    z.writestr(base+"licenses/"+lic, "test-only")
                z.writestr("openjoc/_lib/"+lib, b"test-only")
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
