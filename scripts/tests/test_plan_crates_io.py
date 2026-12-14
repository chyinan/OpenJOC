# SPDX-FileCopyrightText: 2026 OpenJOC contributors
# SPDX-License-Identifier: Apache-2.0

import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest
from unittest import mock


WORKSPACE = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(WORKSPACE / "scripts"))

import plan_crates_io as plan  # noqa: E402


class CratesIoPlanTests(unittest.TestCase):
    def test_public_set_matches_workspace_except_documented_local_packages(self):
        workspace = tomllib.loads((WORKSPACE / "Cargo.toml").read_text())["workspace"]
        names = {
            tomllib.loads((WORKSPACE / member / "Cargo.toml").read_text())["package"]["name"]
            for member in workspace["members"]
        }
        local = {"openjoc-capi", "openjoc-wasm", "gst-plugin-openjoc", "import-etsi-tables"}
        self.assertCountEqual(plan.CRATES, names - local)

    def test_refuse_unstable_tags_and_mismatched_or_private_packages(self):
        packages = [
            dict(name=name, version="1.0.0", publish=None, dependencies=[])
            for name in plan.CRATES
        ]
        metadata = {"packages": packages}
        self.assertEqual(plan.release_version("v1.0.0", metadata), "1.0.0")
        for tag in ("v1.0.0-alpha", "v1.0.1", "main"):
            with self.subTest(tag=tag), self.assertRaises(SystemExit):
                plan.release_version(tag, metadata)
        for change in ({"publish": []}, {"version": "1.2.3"}, {
            "dependencies": [{"path": "tools/tool", "kind": "build", "name": "tool"}],
        }):
            with self.subTest(change=change), mock.patch.dict(packages[-1], change):
                with self.assertRaises(SystemExit):
                    plan.release_version("v1.0.0", metadata)

    def test_retry_only_outputs_missing_packages_and_never_publishes(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            env = {"GITHUB_REF_NAME": "v1.0.0", "GITHUB_OUTPUT": str(output)}
            metadata = {"target_directory": directory, "packages": [
                dict(name=name, version="1.0.0", publish=None, dependencies=[])
                for name in plan.CRATES
            ]}
            with (
                mock.patch.dict(os.environ, env),
                mock.patch.object(plan.subprocess, "check_output", return_value=json.dumps(metadata)),
                mock.patch.object(plan.subprocess, "run") as run,
                mock.patch.object(plan, "needs_upload", side_effect=lambda name, *_: name == "openjoc-cli"),
            ):
                plan.main()
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0][:5], ["cargo", "package", "--locked", "--registry", "crates-io"])
            self.assertEqual(output.read_text(), "args=-p openjoc-cli\n")

    def test_only_identical_non_yanked_archives_can_be_skipped(self):
        with tempfile.TemporaryDirectory() as directory:
            archive = Path(directory) / "release.crate"
            archive.write_bytes(b"release")
            row = dict(name="openjoc-api", vers="1.0.0", yanked=False,
                       cksum=hashlib.sha256(archive.read_bytes()).hexdigest())

            def check(entry):
                with mock.patch.object(plan, "urlopen", return_value=io.BytesIO(json.dumps(entry).encode())):
                    return plan.needs_upload("openjoc-api", "1.0.0", archive)

            self.assertTrue(check(dict(row, vers="0.9.0")))
            self.assertFalse(check(row))
            for change in ({"yanked": True}, {"cksum": "0" * 64}, {"name": "other"}):
                with self.subTest(change=change), self.assertRaises(SystemExit):
                    check(dict(row, **change))
            with mock.patch.object(plan, "urlopen", side_effect=TimeoutError), self.assertRaises(TimeoutError):
                plan.needs_upload("openjoc-api", "1.0.0", archive)


if __name__ == "__main__":
    unittest.main()
