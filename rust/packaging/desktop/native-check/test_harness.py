#!/usr/bin/env python3
"""Unit and negative-control self-tests for the native Mysterium verification harness."""

from __future__ import annotations

import hashlib
import io
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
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

    def test_safe_extract_rejects_tar_symlink_and_hardlink(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            sym_archive = root / "sym.tar.gz"
            with tarfile.open(sym_archive, "w:gz") as tf:
                info = tarfile.TarInfo("link")
                info.type = tarfile.SYMTYPE
                info.linkname = "/etc/passwd"
                tf.addfile(info)
            with self.assertRaisesRegex(cm.CheckFailure, "special archive member"):
                cm.safe_extract_archive(sym_archive, "tar.gz", root / "out1")

            hard_archive = root / "hard.tar.gz"
            with tarfile.open(hard_archive, "w:gz") as tf:
                info = tarfile.TarInfo("hlink")
                info.type = tarfile.LNKTYPE
                info.linkname = "/etc/passwd"
                tf.addfile(info)
            with self.assertRaisesRegex(cm.CheckFailure, "special archive member"):
                cm.safe_extract_archive(hard_archive, "tar.gz", root / "out2")

    def test_safe_extract_rejects_zip_path_traversal_symlink_and_drive_path(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)

            trav = root / "trav.zip"
            with zipfile.ZipFile(trav, "w") as zf:
                zf.writestr("../escape.txt", "bad")
            with self.assertRaisesRegex(cm.CheckFailure, "traversal|unsafe"):
                cm.safe_extract_archive(trav, "zip", root / "out1")

            sym = root / "sym.zip"
            with zipfile.ZipFile(sym, "w") as zf:
                zi = zipfile.ZipInfo("myst_link")
                zi.external_attr = (stat.S_IFLNK | 0o777) << 16
                zf.writestr(zi, "/etc/passwd")
            with self.assertRaisesRegex(cm.CheckFailure, "symlink zip member"):
                cm.safe_extract_archive(sym, "zip", root / "out2")

            for bad_name in ("C:myst.exe", "C:\\myst.exe"):
                drv = root / f"drv_{abs(hash(bad_name))}.zip"
                with zipfile.ZipFile(drv, "w") as zf:
                    zf.writestr(bad_name, "bad")
                with self.assertRaisesRegex(cm.CheckFailure, "drive-qualified|traversal|unsafe"):
                    cm.safe_extract_archive(drv, "zip", root / "out3")

    def test_install_uses_atomic_replace_and_binary_override_skips_verified_mark(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            src = root / "fake-myst"
            src.write_bytes(b"v1-binary")
            spec = cm.BinarySpec(
                os_name="darwin",
                arch="arm64",
                url="https://example.invalid/download/1.38.5/myst.tar.gz",
                sha256="a" * 64,
                archive="tar.gz",
                bin_name="myst",
            )
            install_dir = root / "install"
            bin1 = cm.install_mysterium(spec, install_dir, binary_override=src)
            self.assertFalse((install_dir / cm.VERIFIED_MARK).exists())
            ino1 = bin1.stat().st_ino

            src.write_bytes(b"v2-binary")
            bin2 = cm.install_mysterium(spec, install_dir, binary_override=src)
            self.assertEqual(bin2.read_bytes(), b"v2-binary")
            self.assertFalse((install_dir / cm.VERIFIED_MARK).exists())
            if os.name != "nt":
                self.assertNotEqual(ino1, bin2.stat().st_ino)

    def test_isolated_env_strips_proxies_and_sets_os_docker_host(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            old = os.environ.get("HTTP_PROXY")
            os.environ["HTTP_PROXY"] = "http://127.0.0.1:9999"
            try:
                env = cm.isolated_env(Path(td) / "home")
                self.assertNotIn("HTTP_PROXY", env)
                self.assertNotIn("http_proxy", env)
                if os.name == "nt":
                    self.assertTrue(env["DOCKER_HOST"].startswith("npipe://"))
                else:
                    self.assertTrue(env["DOCKER_HOST"].startswith("unix://"))
            finally:
                if old is None:
                    os.environ.pop("HTTP_PROXY", None)
                else:
                    os.environ["HTTP_PROXY"] = old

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

            cm.verify_keystore_preserved(snap, ks, snap.identity_id)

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

    def test_reparented_orphan_is_discovered_without_hand_registration(self) -> None:
        """Spawn a short parent that spawns a sleeper and exits; assert discovery catches the orphan."""
        with tempfile.TemporaryDirectory() as td:
            parent_script = (
                "import subprocess, sys, time; "
                "subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'], "
                "stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL); "
                "time.sleep(0.3)"
            )
            kwargs = {
                "stdout": subprocess.DEVNULL,
                "stderr": subprocess.DEVNULL,
                "env": cm.isolated_env(Path(td) / "home"),
            }
            if os.name == "nt":
                kwargs["creationflags"] = subprocess.CREATE_NEW_PROCESS_GROUP
            else:
                kwargs["start_new_session"] = True

            parent = subprocess.Popen([sys.executable, "-c", parent_script], **kwargs)
            pgid = parent.pid if os.name != "nt" else None
            pre_descendants: list[int] = []
            try:
                # Wait briefly so the child is spawned while parent is alive.
                deadline = time.monotonic() + 2.0
                while time.monotonic() < deadline and not pre_descendants:
                    pre_descendants = cm.descendant_pids_of(parent.pid)
                    if not pre_descendants:
                        time.sleep(0.05)
                parent.wait(timeout=5)
                self.assertFalse(cm.pid_alive(parent.pid))

                # On POSIX, pass empty tracked list so PGID discovery alone must catch the orphan!
                tracked = [] if os.name != "nt" else pre_descendants
                with self.assertRaisesRegex(cm.CheckFailure, "leaked process"):
                    cm.assert_no_leaked_processes(parent.pid, tracked, pgid=pgid)
            finally:
                for dpid in pre_descendants:
                    cm._kill_pid_force(dpid)
                if pgid is not None:
                    cm._kill_pgid_force(pgid)
                if parent.poll() is None:
                    parent.kill()
                    parent.wait(timeout=5)

            deadline = time.monotonic() + 2.0
            while time.monotonic() < deadline and (
                (pgid is not None and cm.process_group_pids(pgid))
                or any(cm.pid_alive(p) for p in pre_descendants)
            ):
                time.sleep(0.05)
            cm.assert_no_leaked_processes(parent.pid, pre_descendants, pgid=pgid)

    def test_stop_myst_rejects_already_exited_process(self) -> None:
        for hard_kill in (False, True):
            proc = subprocess.Popen([sys.executable, "-c", "pass"])
            proc.wait(timeout=5)
            with self.assertRaisesRegex(
                cm.CheckFailure, r"myst exited on its own \(rc=0\) before stop was requested"
            ):
                cm.stop_myst(proc, cm.free_loopback_port(), [], hard_kill=hard_kill)


if __name__ == "__main__":
    unittest.main(verbosity=2)
