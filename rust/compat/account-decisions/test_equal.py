"""Checks the harness comparison itself, without a pinned application."""

import importlib.util
import unittest
from pathlib import Path

SPEC = importlib.util.spec_from_file_location("decisions_check", Path(__file__).with_name("check.py"))
check = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(check)


class Equal(unittest.TestCase):
    def test_a_boolean_inside_an_array_never_matches_an_integer(self):
        with self.assertRaises(SystemExit):
            check.equal("accounts", [{"pending_canonical_id": True}], [{"pending_canonical_id": 1}])

    def test_arrays_of_different_length_differ(self):
        with self.assertRaises(SystemExit):
            check.equal("steps", [1], [1, 2])

    def test_equal_nested_values_match(self):
        check.equal("accounts", [{"id": 1, "tags": [False, 2.5]}], [{"id": 1, "tags": [False, 2.5]}])


if __name__ == "__main__":
    unittest.main()
