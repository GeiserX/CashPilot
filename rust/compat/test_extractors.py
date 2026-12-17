"""Regression checks for the pinned catalog and storage extractors."""

import runpy
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class Extractors(unittest.TestCase):
    def test_catalog_escapes(self):
        entries = runpy.run_path(str(HERE / "assets/check.py"))["catalog_entries"]
        raw = rb"""actual: "a\x85b"
literal:
  text: "a\\x85b"
mixed: "\\\x85"
"""
        self.assertEqual(dict(entries(raw)), {"actual": "a\x85b", "literal": r"a\x85b", "mixed": "\\\x85"})

    def test_desktop_create_statements(self):
        ddl = runpy.run_path(str(HERE / "storage/check.py"))["desktop_ddl"]
        with tempfile.TemporaryDirectory() as root:
            store = Path(root) / "internal/store"
            store.mkdir(parents=True)
            sql = "CREATE TABLE extra (id INTEGER);\nCREATE UNIQUE INDEX IF NOT EXISTS by_id ON extra(id);\n"
            (store / "extra.go").write_text(f"// CREATE TABLE above, already installed\nconst sql = `{sql}`")
            self.assertEqual(ddl(Path(root), None), sql)
            (store / "store.go").write_text("// missing migration markers")
            with self.assertRaisesRegex(ValueError, "Desktop store changed"):
                ddl(Path(root), None)

    def test_upgrade_desktop_config_ref_count_ignores_comments_and_literals(self):
        count_refs = runpy.run_path(str(HERE / "upgrade-desktop/run.py"))["count_go_package_refs"]
        # Mirrors Go 2.4.0 store.go:290 comment mentioning config.AppDataDir.
        sample = rb"""package store
// Dir is the data folder the store was opened in. Every Desktop process on
// this computer opens the same one (config.AppDataDir), so what they must not
// do at once locks a file in it.
/* block comment mentioning config.Other */
func Open(dataDir string) {
    _ = "string literal config.Quoted"
    _ = `raw string config.Raw`
    _ = myconfig.Ignored()
    _, _ = config.MasterKey(dataDir)
}
"""
        # Naive byte count would see 5 and fail the == 1 seam check.
        self.assertGreater(sample.count(b"config."), 1)
        self.assertEqual(count_refs(sample, "config"), 1)
        two_refs = sample + b"\nfunc extra() { _ = config.AppDataDir() }\n"
        self.assertEqual(count_refs(two_refs, "config"), 2)

    def test_desktop_240_generator_disables_replace_objects_and_copies_atomically(self):
        ns = runpy.run_path(str(HERE / "fixtures/desktop-240/generate.py"))
        git_cmd = ns["git_cmd"]
        atomic_copyfile = ns["atomic_copyfile"]

        cmd = git_cmd(Path("/tmp/repo"), "archive", "--format=tar", "deadbeef")
        self.assertIn("--no-replace-objects", cmd)
        self.assertIn("--no-optional-locks", cmd)

        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            src = root_path / "src.db"
            dst = root_path / "out.db"
            src.write_bytes(b"new-fixture-bytes")
            dst.write_bytes(b"old-fixture-bytes")
            # A mid-copy failure must preserve the previous destination untouched.
            orig_copyfileobj = ns["shutil"].copyfileobj

            def failing_copy(f_in, f_out, *_a, **_kw):
                f_out.write(f_in.read(4))
                raise OSError("simulated mid-copy write failure")

            ns["shutil"].copyfileobj = failing_copy
            try:
                with self.assertRaisesRegex(OSError, "simulated mid-copy"):
                    atomic_copyfile(src, dst)
            finally:
                ns["shutil"].copyfileobj = orig_copyfileobj
            self.assertEqual(dst.read_bytes(), b"old-fixture-bytes")
            self.assertEqual(list(root_path.glob(".*.tmp")), [])

            atomic_copyfile(src, dst)
            self.assertEqual(dst.read_bytes(), b"new-fixture-bytes")
            self.assertEqual(list(root_path.glob(".*.tmp")), [])


if __name__ == "__main__":
    unittest.main()
