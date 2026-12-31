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
SOFA = FIXTURE.parent / "sofa-latency/48000.sofa"
ORDINARY = ROOT / "crates/openjoc-cli/tests/fixtures/container/sine-1000hz-48k-3frames.ec3"
MODES = {"7.1.4": {"layout": "7.1.4"}, "22.2": {"layout": "22.2"},
         "stereo": {"mode": "stereo"}, "D1": {"mode": "binaural", "hrtf": "D1"},
         "D2": {"mode": "binaural", "hrtf": "D2"},
         "drc": {"layout": "7.1.4", "drc": "custom", "drc_boost_percent": 30,
                 "drc_cut_percent": 70, "dialnorm": "analog"},
         "loro": {"mode": "stereo", "downmix": "loro", "drc": "disabled", "dialnorm": "digital"},
         "ltrt": {"mode": "stereo", "downmix": "ltrt", "drc": "disabled", "dialnorm": "digital"},
         "rf": {"layout": "5.1", "drc": "rf"},
         "strict": {"layout": "5.1", "validation_profile": "etsi_strict"},
         "compat": {"layout": "5.1", "validation_profile": "observed_vendor_compat"},
         "custom": {"layout": "studio", "speakers": [openjoc.Speaker("FR", -45, 0), openjoc.Speaker("FL", 45, 0)]},
         "virtual": {"mode": "binaural", "virtual_layout": "7.1.4", "lfe_policy": "equal_power_dual_mono"},
         "sofa": {"mode": "binaural", "virtual_layout": "5.1", "lfe_policy": "equal_power_dual_mono", "sofa": SOFA}}


class Installed(unittest.TestCase):
    def test_native_reference(self):
        with tempfile.TemporaryDirectory() as folder:
            pcm, meta = (Path(folder) / n for n in ("pcm", "metadata"))
            for mode, opts in MODES.items():
                with self.subTest(mode=mode):
                    subprocess.run([os.environ["OPENJOC_REFERENCE"], FIXTURE, mode, pcm, meta,
                                    *([SOFA] if mode == "sofa" else [])], check=True)
                    descriptor, frame_meta = meta.read_text().split("\n---frames---\n", 1)
                    with openjoc.Decoder(**opts) as dec:
                        self.assertEqual(dec.config_descriptor, descriptor)
                    frames = list(openjoc.iter_file(FIXTURE, **opts))
                    self.assertEqual(b"".join(f.pcm.tobytes() for f in frames), pcm.read_bytes())
                    self.assertEqual([f"{f.pcm.shape[0]} {f.pcm.shape[1]} {f.sample_rate} "
                                      f"{-(1 << 63) if f.pts_samples is None else f.pts_samples} {f.layout} "
                                      + " ".join(f.channel_labels) for f in frames],
                                     frame_meta.splitlines())
                    self.assertEqual(openjoc.decode_file(FIXTURE, **opts).pcm.tobytes(), pcm.read_bytes())
                    self.assertTrue(any(np.any(f.pcm) for f in frames))

    def test_advanced_reset_and_defaults(self):
        data = FIXTURE.read_bytes()
        for mode in ("custom", "sofa"):
            opts = MODES[mode]
            expected = openjoc.decode_file(FIXTURE, **opts)
            if mode == "sofa":
                opts = {**opts, "sofa": bytearray(SOFA.read_bytes())}
            with openjoc.Decoder(**opts) as dec:
                if mode == "sofa":
                    opts["sofa"].clear()
                for _ in range(2):
                    frames = dec.feed(data) + dec.finish()
                    self.assertEqual(b"".join(f.pcm.tobytes() for f in frames), expected.pcm.tobytes())
                    dec.flush()
        explicit = openjoc.decode_file(FIXTURE, layout="5.1", drc="line",
                                      dialnorm="default", downmix="auto", validation_profile="auto")
        self.assertEqual(explicit.pcm.tobytes(), openjoc.decode_file(FIXTURE).pcm.tobytes())

    def test_fragmented_feed_flush_preserves_owned_frames(self):
        data = FIXTURE.read_bytes()

        def snapshot(frames):
            return [(f.pcm.tobytes(), f.pts_samples, f.sample_rate, f.layout,
                     f.channel_labels, f.pcm.shape) for f in frames]

        for mode in ("7.1.4", "D1", "drc"):
            with self.subTest(mode=mode), openjoc.Decoder(**MODES[mode]) as dec:
                expected = snapshot(dec.feed(data, pts_samples=48000) + dec.finish())
                self.assertTrue(expected)
                dec.flush()
                # Discard undrained reconstruction state and a partial AU while
                # retaining the already-received, owned Python PCM.
                owned = dec.feed(data[:3 * 4096 + 71], pts_samples=123)
                self.assertTrue(owned)
                self.assertEqual(owned[0].pts_samples, 123)
                held = snapshot(owned)
                dec.flush()

                frames = []
                for offset in range(0, len(data), 287):
                    frames.extend(dec.feed(data[offset:offset + 287],
                                           pts_samples=48000 if offset == 0 else None))
                frames.extend(dec.finish())
                self.assertEqual(snapshot(frames), expected)
                self.assertEqual(snapshot(owned), held)
                self.assertEqual(dec.finish(), [])

    def test_classification_and_inspection(self):
        self.assertEqual(openjoc.classify_file(FIXTURE), "confirmed_joc")
        self.assertEqual(openjoc.classify_file(ORDINARY), "confirmed_non_joc")
        with openjoc.Decoder() as dec:
            empty = dec.inspect()
            self.assertEqual(empty["schema_version"], 1)
            dec.feed(FIXTURE.read_bytes())
            dec.finish()
            live = dec.inspect()
            self.assertEqual(live["inspection_kind"], "live_decode_snapshot")
            self.assertEqual(live["observed_au_count"], 3)
            dec.flush()
            reset = dec.inspect()
            self.assertNotEqual(reset["observation_epoch"], live["observation_epoch"])
            self.assertEqual(reset["observed_au_count"], 0)

    def test_advanced_invalid_arguments(self):
        for options in (
            {"drc": "custom", "drc_cut_percent": 256},
            {"drc": "custom", "drc_boost_percent": -1},
            {"drc_cut_percent": 50},
            {"mode": "speaker", "virtual_layout": "5.1"},
            {"mode": "binaural", "sofa": b""},
            {"mode": "binaural", "sofa": b"test", "hrtf": "D1"},
            {"layout": "studio", "speakers": [openjoc.Speaker("FL", float("nan"), 0)]},
            {"layout": "studio", "speakers": [openjoc.Speaker("FL", 0, 91)]},
            {"layout": "studio", "speakers": [openjoc.Speaker("FL", 0, 0)] * 65},
            {"validation_profile": "unknown"},
            {"dialnorm": "unknown"}, {"downmix": "unknown"},
        ):
            with self.subTest(options=options), self.assertRaises(ValueError):
                openjoc.Decoder(**options)
        with self.assertRaises(openjoc.DecodeError):
            openjoc.Decoder(mode="binaural", sofa=b"not a SOFA file")
        with self.assertRaises(openjoc.DecodeError):
            openjoc.Decoder(layout="studio", speakers=[openjoc.Speaker("A", 30, 0),
                                                       openjoc.Speaker("B", -30, 0)])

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
            with self.assertRaises(openjoc.DecodeError) as got:
                dec.feed(ORDINARY.read_bytes())
                dec.finish()
            self.assertEqual(got.exception.status, 11)

if __name__ == "__main__":
    unittest.main()
