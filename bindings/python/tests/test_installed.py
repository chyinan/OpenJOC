"""Run outside the checkout against a pip-installed wheel; see README."""
import copy
import os
import subprocess
import tempfile
from pathlib import Path
import unittest

import numpy as np
import openjoc

ROOT = Path(__file__).resolve().parents[3]
FIXTURE = ROOT / "crates/openjoc-capi/tests/fixtures/timestamps.ec3"
MODES = {"7.1.4": {"layout": "7.1.4"}, "22.2": {"layout": "22.2"},
         "stereo": {"mode": "stereo"}, "D1": {"mode": "binaural", "hrtf": "D1"},
         "D2": {"mode": "binaural", "hrtf": "D2"}}


class Installed(unittest.TestCase):
    def test_native_reference(self):
        with tempfile.TemporaryDirectory() as folder:
            pcm, meta = (Path(folder) / n for n in ("pcm", "metadata"))
            for mode, opts in MODES.items():
                with self.subTest(mode=mode):
                    subprocess.run([os.environ["OPENJOC_REFERENCE"], FIXTURE, mode, pcm, meta], check=True)
                    frames = list(openjoc.iter_file(FIXTURE, **opts))
                    self.assertEqual(b"".join(f.pcm.tobytes() for f in frames), pcm.read_bytes())
                    self.assertEqual([f"{f.pcm.shape[0]} {f.pcm.shape[1]} {f.sample_rate} "
                                      f"{-(1 << 63) if f.pts_samples is None else f.pts_samples} {f.layout} "
                                      + " ".join(f.channel_labels) for f in frames],
                                     meta.read_text().splitlines())
                    self.assertEqual(openjoc.decode_file(FIXTURE, **opts).pcm.tobytes(), pcm.read_bytes())
                    self.assertTrue(any(np.any(f.pcm) for f in frames))

    def test_chunking_reset_drain_ownership(self):
        expected = openjoc.decode_file(FIXTURE).pcm.tobytes()
        data = FIXTURE.read_bytes()
        with openjoc.Decoder() as dec:
            self.assertEqual(dec.feed(b""), [])
            for size in (1, 47, 4096, 6151, 65536):
                dec.flush()
                frames = []
                for off in range(0, len(data), size):
                    frames.extend(dec.feed(data[off:off + size]))
                frames.extend(dec.finish())
                if size == 1:
                    saved = frames
                self.assertEqual(b"".join(f.pcm.tobytes() for f in frames), expected)
                self.assertEqual(dec.finish(), [])
                with self.assertRaises(RuntimeError):
                    dec.feed(data)
            with self.assertRaises(TypeError):
                copy.copy(dec)
            dec.flush()
            dec.feed(data[:37])
            dec.flush()
            self.assertEqual(b"".join(f.pcm.tobytes() for f in dec.feed(data) + dec.finish()), expected)
        self.assertEqual(b"".join(f.pcm.tobytes() for f in saved), expected)
        dec.close()
        with self.assertRaises(RuntimeError):
            dec.flush()

    def test_timestamped_stream(self):
        payload = FIXTURE.read_bytes()
        with openjoc.Decoder() as dec:
            frames = dec.feed(payload, pts_samples=8000) + dec.finish()
            pts = 8000
            for f in frames:
                self.assertEqual(f.pts_samples, pts)
                pts += len(f.pcm)
            dec.flush()
            with self.assertRaises(ValueError):
                dec.feed(payload, pts_samples=-(1 << 63))
            self.assertTrue(all(f.pts_samples is None for f in dec.feed(payload) + dec.finish()))

    def test_error_handling(self):
        with self.assertRaises(openjoc.DecodeError):
            openjoc.Decoder(layout="unknown-layout")
        with self.assertRaises(ValueError):
            openjoc.Decoder(layout="7.1.4\x00other")
        with openjoc.Decoder() as dec:
            with self.assertRaises(openjoc.DecodeError):
                dec.feed(FIXTURE.read_bytes()[:19])
                dec.finish()
            dec.flush()
            ordinary = ROOT / "crates/openjoc-cli/tests/fixtures/container/sine-1000hz-48k-3frames.ec3"
            with self.assertRaises(openjoc.DecodeError) as got:
                dec.feed(ordinary.read_bytes())
                dec.finish()
            self.assertEqual(got.exception.status, 11)

if __name__ == "__main__":
    unittest.main()
