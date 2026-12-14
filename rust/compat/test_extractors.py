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


if __name__ == "__main__":
    unittest.main()
