"""Regression check for the Desktop upgrade overlay."""

import runpy
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class Extractors(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
