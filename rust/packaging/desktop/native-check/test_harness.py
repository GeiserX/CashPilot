#!/usr/bin/env python3
"""Unit and negative-control self-tests for the native Mysterium verification harness."""

from __future__ import annotations

import hashlib
import io
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_mysterium as cm


class CatalogAndInstallTests(unittest.TestCase):
    def test_parse_real_catalog_overlay_has_all_four_platforms(self) -> None:
        specs = cm.parse_mysterium_catalog(cm.DEFAULT_CATALOG_OVERLAY)
        by_target = {(s.os_name, s.arch): s for s in specs}
        for target in (
            ("darwin", "amd64"),
            ("darwin", "arm64"),
            ("linux", "amd64"),
            ("windows", "amd64"),
        ):
            self.assertIn(target, by_target)
            spec = by_target[target]
            self.assertTrue(spec.url.startswith("https://"))
            self.assertEqual(len(spec.sha256), 64)
            self.assertTrue(spec.bin_name.startswith("myst"))
            self.assertEqual(spec.version, "1.38.5")

        win = by_target[("windows", "amd64")]
        self.assertEqual(win.archive, "zip")
        self.assertEqual(win.bin_name, "myst.exe")
        self.assertIn("--userspace", win.args)
        self.assertIn("100.64.0.0/10", win.firewall_block)

    def test_verify_sha256_negative_control_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            sample = Path(td) / "myst.tar.gz"
            sample.write_bytes(b"real-payload")
            good = hashlib.sha256(b"real-payload").hexdigest()
            self.assertEqual(cm.verify_sha256(sample, good), good)
            with self.assertRaisesRegex(cm.CheckFailure, "SHA-256 mismatch"):
                cm.verify_sha256(sample, "0" * 64)

    def test_safe_extract_rejects_tar_path_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive = root / "evil.tar.gz"
            with tarfile.open(archive, "w:gz") as tf:
                info = tarfile.TarInfo("../escape.txt")
                payload = b"bad"
                info.size = len(payload)
                tf.addfile(info, io.BytesIO(payload))
            with self.assertRaisesRegex(cm.CheckFailure, "traversal|unsafe"):
                cm.safe_extract_archive(archive, "tar.gz", root / "out")

    def test_safe_extract_rejects_zip_path_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            archive = root / "evil.zip"
            with zipfile.ZipFile(archive, "w") as zf:
                zf.writestr("../escape.txt", "bad")
            with self.assertRaisesRegex(cm.CheckFailure, "traversal|unsafe"):
                cm.safe_extract_archive(archive, "zip", root / "out")

    def test_offline_args_have_zero_live_endpoints(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            args = cm.build_offline_myst_args(
                Path(td) / "myst", Path(td) / "state", 40555, 40556
            )
            joined = " ".join(args)
            self.assertIn("--network=localnet", joined)
            self.assertIn("--consumer", joined)
            self.assertIn("--userspace", joined)
            self.assertIn("--quality.type=none", joined)
            self.assertIn("--location.type=manual", joined)
            self.assertIn("--local-service-discovery=false", joined)
            self.assertNotIn("mysterium.network", joined)
            self.assertNotIn("mystnodes.com", joined)


class IdentityAndLeakNegativeControls(unittest.TestCase):
    def test_identity_corrupted_fails_red(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ks = Path(td) / "keystore"
            ks.mkdir()
            keyfile = ks / "UTC--2026-01-01T00-00-00Z--0x1111111111111111111111111111111111111111"
            keyfile.write_bytes(b'{"address":"1111111111111111111111111111111111111111"}')
            snap = cm.snapshot_keystore(ks, "0x1111111111111111111111111111111111111111")

            # Clean check passes.
            cm.verify_keystore_preserved(snap, ks, snap.identity_id)

            # Mutated key byte must fail red.
            keyfile.write_bytes(b'{"address":"2222222222222222222222222222222222222222"}')
            with self.assertRaisesRegex(cm.CheckFailure, "identity keystore mismatch"):
                cm.verify_keystore_preserved(snap, ks, snap.identity_id)

    def test_identity_missing_fails_red(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ks = Path(td) / "keystore"
            ks.mkdir()
            (ks / "UTC--key").write_bytes(b"key-bytes")
            snap = cm.snapshot_keystore(ks, "0x1111111111111111111111111111111111111111")
            shutil.rmtree(ks)
            with self.assertRaisesRegex(cm.CheckFailure, "keystore directory missing"):
                cm.verify_keystore_preserved(snap, ks)

    def test_identity_id_change_fails_red(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ks = Path(td) / "keystore"
            ks.mkdir()
            (ks / "UTC--key").write_bytes(b"key-bytes")
            snap = cm.snapshot_keystore(ks, "0x1111111111111111111111111111111111111111")
            with self.assertRaisesRegex(cm.CheckFailure, "identity ID changed"):
                cm.verify_keystore_preserved(
                    snap, ks, "0x2222222222222222222222222222222222222222"
                )

    def test_leaked_child_process_fails_red(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            survivor = cm._spawn_detached_sleeper(Path(td) / "home")
            try:
                self.assertTrue(cm.pid_alive(survivor.pid))
                with self.assertRaisesRegex(cm.CheckFailure, "leaked process"):
                    cm.assert_no_leaked_processes(0, [survivor.pid])
            finally:
                survivor.kill()
                survivor.wait(timeout=5)
            # Once killed, the check passes.
            cm.assert_no_leaked_processes(0, [survivor.pid])


if __name__ == "__main__":
    unittest.main(verbosity=2)
