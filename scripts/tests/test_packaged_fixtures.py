"""Keep crate-local test assets identical to their repository sources."""

from pathlib import Path
import unittest


CRATES = Path(__file__).resolve().parents[2] / "crates"


class PackagedFixturesTests(unittest.TestCase):
    def test_api_and_capi_mirrors(self):
        api = CRATES / "openjoc-api/tests"
        capi = CRATES / "openjoc-capi/tests"
        cli = CRATES / "openjoc-cli/tests/fixtures"
        lifecycle = CRATES / "openjoc-wasm/testdata/joc.lifecycle.ec3"
        mirrors = [
            (api / "fixtures/timestamps.ec3", cli / "timestamps.ec3"),
            (CRATES / "openjoc-wasm/testdata/joc.ec3", cli / "joc.ec3"),
            (CRATES.parent / "fixtures/speaker-layouts/studio-irregular.json",
             cli / "studio-irregular.json"),
            (CRATES.parent / "fixtures/adm/reconstructed-scene.json",
             CRATES / "openjoc-cli/fixtures/adm/reconstructed-scene.json"),
            (lifecycle, api / "fixtures/joc.lifecycle.ec3"),
            (lifecycle, capi / "fixtures/joc.lifecycle.ec3"),
            (CRATES / "openjoc-wasm/tests/support/sofa.rs", api / "support/sofa.rs"),
        ]
        for name in ("legacy_interpolation.rs", "sparse.rs"):
            mirrors.append((CRATES / "openjoc-sofa/tests/support" / name, api / "support" / name))
        for rate in (24000, 44100, 48000, 96000):
            path = f"fixtures/sofa-latency/{rate}.sofa"
            mirrors.append((CRATES / "openjoc-ffmpeg/tests" / path, capi / path))
        for original, mirror in mirrors:
            with self.subTest(mirror=mirror):
                self.assertFalse(mirror.is_symlink(), "Cargo needs a portable, crate-local file")
                self.assertTrue(mirror.read_bytes() == original.read_bytes(), f"copy from {original}")
