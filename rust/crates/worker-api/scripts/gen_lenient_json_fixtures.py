#!/usr/bin/env python3
"""Generate CPython json.dumps + health_probe.fingerprint fixtures for lenient_json.rs.

Usage:
    python3 rust/crates/worker-api/scripts/gen_lenient_json_fixtures.py
"""
from __future__ import annotations

import hashlib
import json
from pathlib import Path

CASES: list[tuple[str, str]] = [
    ("int_zero", "0"),
    ("int_neg_zero", "-0"),
    ("int_pos", "42"),
    ("int_neg", "-42"),
    ("int_gt_u64", "184467440737095516160000000001"),
    ("int_neg_gt_i64", "-184467440737095516160000000001"),
    ("float_zero", "0.0"),
    ("float_neg_zero", "-0.0"),
    ("float_one", "1.0"),
    ("float_neg_one", "-1.0"),
    ("float_tenth", "0.1"),
    ("float_roundtrip", "0.30000000000000004"),
    ("float_decimal", "12.34"),
    ("float_1e15", "1e15"),
    ("float_9999999999999999", "9999999999999999.0"),
    ("float_1e16", "1e16"),
    ("float_neg_1e16", "-1e16"),
    ("float_1_25e16", "1.25e16"),
    ("float_1e_neg4", "1e-4"),
    ("float_1e_neg5", "1e-5"),
    ("float_neg_1e_neg5", "-1e-5"),
    ("float_1e_neg7", "1e-7"),
    ("float_1_234e_neg7", "1.234e-7"),
    ("float_1_5e300", "1.5e300"),
    ("float_neg_1_5e300", "-1.5e300"),
    ("float_1e308", "1e308"),
    ("float_max", "1.7976931348623157e308"),
    ("float_subnormal_min", "5e-324"),
    ("nonfinite_nan", "NaN"),
    ("nonfinite_inf", "Infinity"),
    ("nonfinite_neg_inf", "-Infinity"),
    ("nonfinite_overflow_pos", "1e400"),
    ("nonfinite_overflow_neg", "-1e400"),
    ("str_escapes", r'"\b\f\n\r\t\\\""'),
    ("str_ctrl_del_latin1", r'"\u0000\u001f\u007f\u0080"'),
    ("str_non_ascii_bmp", '"caf\u00e9"'),
    ("str_cjk", '"\u4e2d\u6587"'),
    ("str_surrogate_pair_emoji", r'"\ud83d\ude00"'),
    ("str_literal_emoji", '"a\U0001f680b"'),
    ("str_lone_high_surrogate", r'"\ud800"'),
    ("str_lone_low_surrogate", r'"\udfff"'),
    ("str_mixed_lone_surrogates", r'"x\ud800y\udfffz"'),
    ("obj_dup_keys", '{"a": 1, "a": 2}'),
    ("obj_bigint_sorted", '{"b": 1, "a": 184467440737095516160000000001}'),
    ("obj_sort_unicode_and_emoji", r'{"\u00e9": 1, "a": 2, "\ud83d\ude00": 3}'),
    ("obj_sort_lone_surrogates", r'{"\ud800": 1, "\ue000": 2, "\udfff": 3}'),
    ("obj_sort_supplementary_vs_pua", r'{"\ud83d\ude00": 1, "\ue000": 2}'),
    (
        "probe_spec_realistic",
        '{"cmd": ["sh", "-c", "echo caf\u00e9"], "timeout": 10.0, "threshold": 1e-7, '
        '"checks": [{"pattern": "ok", "min_matches": 1}]}',
    ),
]

ERROR_CASES: list[tuple[str, str]] = [
    ("err_unicode_escape_plus", r'"\u+041"'),
    ("err_int_exceeds_4300_digits", "9" * 4301),
    ("err_neg_int_exceeds_4300_digits", "-" + "9" * 4301),
]


def main() -> None:
    out_path = (
        Path(__file__).resolve().parent.parent
        / "tests"
        / "fixtures"
        / "lenient_json_python.json"
    )
    out_path.parent.mkdir(parents=True, exist_ok=True)
    rows = []
    for name, raw_input in CASES:
        obj = json.loads(raw_input)
        # Matches app/health_probe.py:185 exactly (ensure_ascii defaults to True).
        canonical = json.dumps(obj, sort_keys=True, separators=(",", ":"))
        fingerprint = hashlib.sha256(canonical.encode()).hexdigest()[:16]
        rows.append(
            {
                "name": name,
                "input": raw_input,
                "canonical": canonical,
                "fingerprint": fingerprint,
            }
        )
    for name, raw_input in ERROR_CASES:
        try:
            json.loads(raw_input)
        except Exception as exc:
            error_class = type(exc).__name__
        else:
            raise SystemExit(f"expected CPython json.loads to reject error case {name!r}")
        rows.append(
            {
                "name": name,
                "input": raw_input,
                "error_class": error_class,
            }
        )
    out_path.write_text(json.dumps(rows, indent=2, ensure_ascii=True) + "\n", encoding="utf-8")
    print(f"Wrote {len(rows)} fixtures to {out_path}")


if __name__ == "__main__":
    main()
