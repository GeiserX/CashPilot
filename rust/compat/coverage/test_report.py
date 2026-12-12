"""Regression tests for Linux HTTP comparison summaries."""

import io
import unittest
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from tempfile import TemporaryDirectory

import report


class ReportTests(unittest.TestCase):
    def test_inventory_and_required_results(self):
        routes = report.inventory()
        expected = report.required()
        self.assertEqual(len(routes), 222)
        self.assertLessEqual(set(expected), routes)
        self.assertEqual(len(expected), 195)
        self.assertEqual(expected.total(), 200)
        self.assertEqual(
            {key for key, count in expected.items() if count > 1},
            {
                "server GET /static/{path:path}",
                "server HEAD /static/{path:path}",
                "server GET /i18n/{locale}.js",
                "server HEAD /i18n/{locale}.js",
                "worker GET /api/health",
            },
        )

    def test_dispatch_and_denials_do_not_imply_success(self):
        routes = {"server GET /", "server GET /api/docs", "worker GET /"}
        lines = [
            "pages partial DOM checks (no full HTML credit) matched 7/7",
            "2026-01-01T00:00:00Z server GET / success=1 full=1",
            "server GET / success=1 full=1 partial DOM",
            "server GET /api/docs success=0 full=0 cases=4/4",
            "worker GET / success=1 full=1",
        ]
        results = report.observations(lines, routes, Counter())
        output = report.markdown(routes, *results)
        self.assertIn("| server | 2 | 2 | 1 | 0 | 0 |", output)
        self.assertIn("| worker | 1 | 1 | 1 | 1 | 1 |", output)
        self.assertIn("`server GET /` — no comparison result", output)
        self.assertIn("`server GET /api/docs` — no matched 2xx", output)
        self.assertNotIn("`worker GET /`", output)

    def test_any_success_but_every_suite_must_be_full(self):
        key = "worker GET /api/health"
        lines = [f"{key} success=0 full=0", f"{key} success=1 full=1 cases=1/1"]
        for order in (lines, reversed(lines)):
            results = report.observations(order, {key}, Counter({key: 2}))
            self.assertEqual(results, ({key}, {key}, set()))
            self.assertIn(f"`{key}` — matched 2xx, incomplete", report.markdown({key}, *results))

    def test_selected_subset_cannot_be_full(self):
        key = "server GET /api/status"
        results = report.observations([f"{key} success=1 full=1 cases=8/9"], {key}, Counter())
        self.assertEqual(results, ({key}, {key}, set()))

    def test_invalid_counts_and_unknown_operations_fail(self):
        for line in (
            "server GET / success=1 full=1 cases=0/0",
            "worker GET /unknown success=1 full=1",
        ):
            with self.subTest(line=line), self.assertRaises(ValueError):
                report.observations([line], {"server GET /"}, Counter())

    def test_each_expected_line_is_required_even_for_overlaps_and_denials(self):
        expected = report.required()
        for key in (
            "server GET /api/docs",
            "server GET /metrics",
            "worker GET /api/health",
            "server HEAD /static/{path:path}",
        ):
            keys = list(expected.elements())
            keys.remove(key)
            keys.append("server GET /api/status")
            lines = (f"{operation} success=0 full=0" for operation in keys)
            with self.subTest(key=key), self.assertRaises(ValueError) as error:
                report.observations(lines, report.inventory(), expected)
            self.assertIn(key, str(error.exception))

    def test_cli_requires_inventory_confirmation_and_complete_stdout(self):
        with TemporaryDirectory() as directory:
            path = Path(directory)
            output = io.StringIO()
            with redirect_stdout(output), redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as missing:
                    report.main(["--inventory-passed", str(path)])
                self.assertNotEqual(missing.exception.code, 0)
                manifest = (report.HERE / "required.txt").read_text().strip()
                for section in manifest.split("\n\n"):
                    header, *keys = section.splitlines()
                    output_path = path / (header.removeprefix("# ") + ".txt")
                    output_path.write_text("".join(f"{key} success=1 full=1\n" for key in keys))
                with self.assertRaises(SystemExit) as unconfirmed:
                    report.main([str(path)])
                self.assertNotEqual(unconfirmed.exception.code, 0)
                self.assertEqual(output.getvalue(), "")
                report.main(["--inventory-passed", str(path)])
            (path / "assets-http.txt").write_text((path / "control-http.txt").read_text())
            with self.assertRaises(ValueError):
                list(report.suite_results(path, report.inventory()))
            self.assertIn("| server | 177 | 177 | 150 | 150 | 150 |", output.getvalue())
            self.assertIn("| worker | 45 | 45 | 45 | 45 | 45 |", output.getvalue())


if __name__ == "__main__":
    unittest.main()
