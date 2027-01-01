from pathlib import Path
import hashlib
import json
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import verify_session_contracts as gate


class SessionContractTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.capture = self.root / "capture"
        self.capture.mkdir()
        for name, data in {"case.f32le": bytes(range(32)), "case.txt": b"push=Ok\nframe=exact\n"}.items():
            (self.capture / name).write_bytes(data)
        self.expected = {p.name: gate.file_record(p) for p in self.capture.iterdir()}

    def test_complete_files_match(self):
        self.assertEqual(gate.compare_capture(self.capture, self.expected), self.expected)

    def test_single_bit_pcm_and_event_changes_fail(self):
        original = {p.name: p.read_bytes() for p in self.capture.iterdir()}
        for name, data in original.items():
            with self.subTest(name=name):
                changed = bytearray(data)
                changed[-1] ^= 1
                (self.capture / name).write_bytes(changed)
                with self.assertRaisesRegex(gate.ContractError, "capture differs"):
                    gate.compare_capture(self.capture, self.expected)
                (self.capture / name).write_bytes(data)

    def test_length_difference_fails(self):
        with (self.capture / "case.f32le").open("ab") as stream:
            stream.write(b"\0")
        with self.assertRaisesRegex(gate.ContractError, "capture differs"):
            gate.compare_capture(self.capture, self.expected)

    def test_missing_capture_fails(self):
        (self.capture / "case.txt").unlink()
        with self.assertRaisesRegex(gate.ContractError, "missing=.*case.txt"):
            gate.compare_capture(self.capture, self.expected)

    def test_extra_capture_fails(self):
        (self.capture / "extra.txt").write_bytes(b"unexpected")
        with self.assertRaisesRegex(gate.ContractError, "extra=.*extra.txt"):
            gate.compare_capture(self.capture, self.expected)

    def test_directory_instead_of_file_fails(self):
        path = self.capture / "case.txt"
        path.unlink()
        path.mkdir()
        with self.assertRaisesRegex(gate.ContractError, "not a regular"):
            gate.compare_capture(self.capture, self.expected)

    def test_symlink_file_fails(self):
        path = self.capture / "case.txt"
        data = path.read_bytes()
        path.unlink()
        other = self.root / "other.txt"
        other.write_bytes(data)
        try:
            path.symlink_to(other)
        except OSError as error:
            self.skipTest(f"symlinks unavailable: {error}")
        with self.assertRaisesRegex(gate.ContractError, "not a regular"):
            gate.compare_capture(self.capture, self.expected)

    def test_integrated_negative_control_preserves_captures_and_expected(self):
        snapshot = json.dumps(self.expected, sort_keys=True)
        result = gate.check_mutation_sensitivity(self.capture, self.expected, self.root / "negative")
        self.assertEqual(result, ["case.f32le", "case.txt"])
        self.assertEqual(json.dumps(self.expected, sort_keys=True), snapshot)
        self.assertEqual(gate.compare_capture(self.capture, self.expected), self.expected)

    def test_negative_control_detects_broken_comparator(self):
        with mock.patch.object(gate, "compare_capture", return_value={}):
            with self.assertRaisesRegex(gate.ContractError, "escaped comparison"):
                gate.check_mutation_sensitivity(self.capture, self.expected, self.root / "negative")

    def test_persisted_expected_values_preserve_independent_recapture(self):
        manifest = gate.load_manifest(gate.ROOT / gate.MANIFEST)
        # Pin the entire previous manifest, not just its origin archive.
        # Previous live file maps and the new independent zero-continuation
        # file maps must both remain exact; no expected-value generation.
        previous_commit = "bae6322ee5cc12679baba57c4fea561fb50c7975"
        previous_sha256 = "67cbadaa7dece4e009427fb0c5c2069fe7982c2a5b8cf23d3c6c8f14453bae3b"
        previous_bytes = subprocess.check_output(
            ["git", "show", f"{previous_commit}:{gate.MANIFEST.as_posix()}"],
            cwd=gate.ROOT,
        )
        self.assertEqual(hashlib.sha256(previous_bytes).hexdigest(), previous_sha256)
        previous = json.loads(previous_bytes)
        recapture = manifest["provenance"]["tail_clip_gain_recapture"]
        self.assertEqual(recapture["previous_manifest_commit"], previous_commit)
        self.assertEqual(recapture["previous_manifest_sha256"], previous_sha256)
        self.assertEqual(recapture["contract_revision"], "tail-clip-gain-1")
        ref_patch = gate.ROOT / gate.MANIFEST.parent / "tail-clip-gain-continuation.patch"
        self.assertEqual(
            hashlib.sha256(ref_patch.read_bytes()).hexdigest(),
            "706e03a699581aed3124e601d11464b498912d76f954e06e1f7c7523c5540059",
        )
        for key, value in previous["provenance"].items():
            self.assertEqual(manifest["provenance"][key], value)
        self.assertEqual(manifest["inputs"], previous["inputs"])
        self.assertEqual(manifest["schema_version"], previous["schema_version"])
        frozen = {
            "constructors": (16, 16, "4b98cf35d42b9b1dee14edc0572c703b4bdc9e5290086b4a50fb5909d424302a",
                             "de0cbbfd7afee2d3f774c12679c3e6964fc714bc6fa95c8f60a895b7e76f1e53"),
            "terminal": (28, 28, "6a33a9b48b79ed17571480e39e44257b260588fcd592f373031b7d7cbb0b9f5c",
                         "2a95007bc2f6415db435f24fa2b415f804afd480e1f336a7af20b3b3a38d101a"),
            "lifecycle": (48, 44, "61321ba0c56fd3feb2baf61e63e4c093e84db33e339063265453b8af8c81c2a6",
                          "5c2f4866a7b09f085b6d8163bb69bf0395fa388f6e9984e6de161ce36b6da883"),
        }
        for name, (cases, changes, previous_digest, corrected_digest) in frozen.items():
            suite = manifest["suites"][name]
            old_suite = previous["suites"][name]
            self.assertEqual(suite["cases"], cases)
            self.assertEqual(len(suite["files"]), cases * 2)
            self.assertEqual(
                {key: value for key, value in suite.items() if key != "files"},
                {key: value for key, value in old_suite.items() if key != "files"},
            )
            self.assertEqual(set(suite["files"]), set(old_suite["files"]))
            for files, digest in ((old_suite["files"], previous_digest),
                                  (suite["files"], corrected_digest)):
                encoded = json.dumps(files, sort_keys=True, separators=(",", ":")).encode()
                self.assertEqual(hashlib.sha256(encoded).hexdigest(), digest)
            changed = 0
            for filename, record in suite["files"].items():
                old = old_suite["files"][filename]
                self.assertEqual(record["bytes"], old["bytes"])
                if record != old:
                    self.assertTrue(filename.endswith(".f32le"))
                    self.assertGreater(record["bytes"], 0)
                    changed += 1
            self.assertEqual(changed, changes)
        gate.verify_inputs(gate.ROOT, manifest)

    def test_release_lock_admission_is_version_only_and_preserves_frozen_hash(self):
        manifest = gate.load_manifest(gate.ROOT / gate.MANIFEST)
        expected = manifest["inputs"]["Cargo.lock"]
        original = (gate.ROOT / "Cargo.lock").read_bytes()
        path = self.root / "Cargo.lock"
        path.write_bytes(original)
        self.assertTrue(gate.release_lock_matches(path, expected))
        self.assertEqual(path.read_bytes(), original)
        cases = [
            (b'version = "0.24.1"', b'version = "0.24.0"'),
            (b'version = "0.24.1"', b'version = "0.21.1"'),
            (b'version = "0.24.1"', b'version = "0.19.0"'),
            (b'name = "openjoc-api"', b'name = "renamed-api"'),
            (b'name = "adler2"\nversion = "2.0.1"', b'name = "adler2"\nversion = "2.0.2"'),
            (b'checksum = "320119', b'checksum = "000119'),
            (b' "derive_arbitrary",', b' "adler2",'),
            (b' "derive_arbitrary",\n', b''),
            (b'name = "adler2"', b'name = "openjoc-api"'),
            (b'name = "openjoc-api"\nversion = "0.24.1"', b'name = "openjoc-api"\nversion = "0.24.1"\nsource = "git+https://example.invalid"'),
            (b' "openjoc-api",\n "openjoc-eac3",', b' "openjoc-eac3",\n "openjoc-api",'),
        ]
        for old, new in cases:
            with self.subTest(new=new):
                self.assertIn(old, original)
                path.write_bytes(original.replace(old, new, 1))
                self.assertFalse(gate.release_lock_matches(path, expected))
        for unapproved in (b'0.22.2', b'0.23.1', b'0.24.2'):
            path.write_bytes(original.replace(
                b'version = "0.24.1"', b'version = "' + unapproved + b'"'
            ))
            self.assertFalse(gate.release_lock_matches(path, expected))
        path.write_bytes(original + b'\n')
        self.assertFalse(gate.release_lock_matches(path, expected))

    def _manifest(self):
        return {"schema_version": 1, "suites": {name: {"cases": 1, "files": self.expected.copy()} for name in gate.SUITES}}

    def _load(self, manifest):
        path = self.root / "manifest.json"
        path.write_text(json.dumps(manifest), encoding="utf-8")
        return gate.load_manifest(path)

    def test_empty_or_incomplete_manifest_fails(self):
        for suites in ({}, {"constructors": {"cases": 0, "files": {}}}):
            with self.assertRaises(gate.ContractError):
                self._load({"schema_version": 1, "suites": suites})
        manifest = self._manifest()
        manifest["suites"]["terminal"]["files"] = {}
        with self.assertRaises(gate.ContractError):
            self._load(manifest)

    def test_path_traversal_in_manifest_fails(self):
        manifest = self._manifest()
        files = manifest["suites"]["terminal"]["files"]
        files["../outside.txt"] = files.pop("case.txt")
        with self.assertRaisesRegex(gate.ContractError, "invalid capture filename"):
            self._load(manifest)

    def test_duplicate_json_keys_fail(self):
        path = self.root / "manifest.json"
        path.write_text('{"schema_version":1,"schema_version":1}', encoding="utf-8")
        with self.assertRaisesRegex(gate.ContractError, "duplicate manifest key"):
            gate.load_manifest(path)

    def test_missing_transcript_pair_fails(self):
        manifest = self._manifest()
        files = manifest["suites"]["terminal"]["files"]
        files["other.f32le"] = files.pop("case.txt")
        with self.assertRaisesRegex(gate.ContractError, "unpaired"):
            self._load(manifest)

    def test_input_hash_mismatch_fails(self):
        with self.assertRaisesRegex(gate.ContractError, "capture harness changed"):
            gate.verify_inputs(self.capture, {"inputs": {"case.txt": "0" * 64}})

    def test_output_is_create_only(self):
        marker = self.capture / "case.txt"
        before = marker.read_bytes()
        with mock.patch.object(gate, "run_checked") as run:
            self.assertEqual(gate.main(["--output-dir", str(self.capture)]), 1)
            run.assert_not_called()
        self.assertEqual(marker.read_bytes(), before)

    def test_missing_inputs_leave_failure_report_without_running_cargo(self):
        output = self.root / "output"
        with mock.patch.object(gate, "run_checked") as run:
            self.assertEqual(gate.main(["--root", str(self.root), "--output-dir", str(output)]), 1)
            run.assert_not_called()
        self.assertEqual(json.loads((output / "report.json").read_text())["result"], "FAIL")

    def test_successful_cargo_with_no_captures_fails_closed(self):
        output = self.root / "no-captures"
        with mock.patch.object(gate, "run_checked", return_value="mock toolchain"), mock.patch.object(gate, "source_record", return_value={}):
            self.assertEqual(gate.main(["--output-dir", str(output)]), 1)
        report = json.loads((output / "report.json").read_text())
        self.assertEqual(report["result"], "FAIL")
        self.assertIn("capture file set differs", report["error"])
        self.assertEqual(report["suites"]["constructors"]["result"], "FAIL")

    def test_toolchain_is_explicit_and_no_update_mode_exists(self):
        parser = gate.argument_parser()
        args = parser.parse_args(["--output-dir", "new-run"])
        self.assertEqual(args.toolchain, "1.99.0")
        self.assertFalse(any("--update" in action.option_strings for action in parser._actions))


if __name__ == "__main__":
    unittest.main()
