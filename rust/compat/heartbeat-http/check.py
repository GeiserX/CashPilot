"""Compare a pinned FastAPI heartbeat sequence with the in-process Rust router."""

import argparse
import json
import subprocess
import sys
from decimal import Decimal
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory

HERE = Path(__file__).resolve().parent
PIN = "c3c833f44ac80b9286c31cd9650ce6cd307e5ebf"
SOURCE_DIGEST = "7f57ae8e4f32eb4c09f4d17276db130e4be6e6460bcceb53fb1b79f13f01524b"


def verify(source):
    files = [source / "pyproject.toml", source / "uv.lock"]
    files.extend(sorted(path for path in (source / "app").rglob("*") if path.suffix in {".py", ".json"}))
    digest = sha256()
    for path in files:
        digest.update(path.relative_to(source).as_posix().encode() + b"\0")
        digest.update(sha256(path.read_bytes()).digest())
    if digest.hexdigest() != SOURCE_DIGEST:
        raise SystemExit(f"Expected the Python sources and dependencies from {PIN} under {source}")


def case(label, body, *, caller="box", activity="disabled", status=200, **facts):
    probe = dict(caller=caller, activity=activity, body=json.dumps(body, ensure_ascii=False, allow_nan=False))
    return label, probe, status, facts


def cases():
    yield case("missing caller", {"name": "ghost", "caller": "ghost"}, caller=None, status=401)
    yield case("wrong caller", {"name": "box", "client_id": "ghost"}, status=403)
    yield case("empty identity", {"name": ""}, status=400)
    yield "malformed JSON", dict(caller="box", activity="disabled", body='{"name":'), 422, {}
    for label, invalid in (
        ("null body", None),
        ("positional body", ["box"]),
        ("missing name", {"client_id": "box"}),
        ("numeric name", {"name": 9}),
        ("null client", {"name": "box", "client_id": None}),
        ("null url", {"name": "box", "url": None}),
        ("null inventory", {"name": "box", "containers": None}),
        ("invalid container", {"name": "box", "containers": [{}, False]}),
        ("invalid app", {"name": "box", "apps": ["grass"]}),
        ("null system info", {"name": "box", "system_info": None}),
        ("invalid activity", {"name": "box", "activity": []}),
        ("invalid new id", {"name": "box", "new_client_id": 7}),
    ):
        yield case(label, invalid, status=422)

    yield case("fallback name", {"name": "box"}, worker_id=7, complete=False, no_earnings=True)
    yield case(
        "same series and explicit empty inventory",
        {"name": "box", "system_info": {"version": " v3.1.9 ", "containers_listed": True}, "activity": None},
        complete=True,
        version_skew=False,
    )
    yield case(
        "renamed with measured zero",
        {
            "name": "café",
            "client_id": "box",
            "containers": [{"slug": "grass"}],
            "system_info": {"version": "3.0.9", "proxied": None},
        },
        worker_id=7,
        complete=False,
        version_skew=True,
        total_usd=0.0,
    )
    yield case(
        "unknown with placeholder and absent platform",
        {"name": "other", "containers": [{"slug": "titan"}, {"slug": "absent"}], "system_info": {"version": "dev"}},
        caller="other",
        worker_id=8,
        complete=True,
        version_skew=False,
        total_usd=None,
    )
    yield case(
        "desktop shared zero and unknown",
        {
            "name": "desk",
            "apps": [{"slug": "titan"}, {"slug": " grass "}],
            "containers": [{"slug": "grass"}],
            "system_info": {"device_type": "desktop", "version": "1.0.0"},
        },
        caller="desk",
        worker_id=9,
        reference_version=None,
        version_skew=False,
        total_usd=0.0,
    )
    yield case(
        "deduplicated sorted rounded readings",
        {
            "name": "",
            "client_id": "box",
            "apps": [{"slug": "paid"}, {"slug": " "}, {}],
            "containers": [{"slug": "titan"}, {"slug": "paid"}, {"slug": "grass"}],
            "extra": 5,
        },
        worker_id=7,
        total_usd=1.2346,
    )
    for label, version, skew in (
        ("major change", "4.1", True),
        ("unknown version", None, False),
        ("malformed release", "2.0.1-rc", False),
        ("non-text version", 7, False),
        ("invalid digits", "2.0.²", False),
    ):
        yield case(label, {"name": "box", "system_info": {"version": version}}, version_skew=skew)
    for flag in ("routes_read", "proxied_listed"):
        yield case(flag, {"name": "box", "system_info": {"containers_listed": True, flag: False}}, complete=False)
    yield case("enabled without window", {"name": "box"}, activity="accept")
    for mode in ("disabled", "accept", "retry"):
        yield case(f"window {mode}", {"name": "box", "activity": {"sequence": 1}}, activity=mode)
    yield case("invalid after success", {"name": "next", "apps": {}}, caller="next", status=422)
    yield case("next ID", {"name": "fresh"}, caller="fresh", worker_id=10, no_earnings=True)


def unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate key in replay JSON")
    return result


def reject_constant(value):
    raise ValueError(f"Invalid JSON number {value}")


def decode(raw):
    # Decimal keeps every digit, so 1.23460000000000001 stays apart from 1.2346.
    return json.loads(raw, object_pairs_hook=unique, parse_constant=reject_constant, parse_float=Decimal)


def tagged(value):
    if isinstance(value, float):
        value = Decimal(repr(value))
    if isinstance(value, Decimal):
        # Compare decimals by exact value, never equal to an integer or a boolean.
        return {"decimal": str(value.normalize())}
    if isinstance(value, dict):
        return {key: tagged(item) for key, item in value.items()}
    if isinstance(value, list):
        return [tagged(item) for item in value]
    return value


def canonical(value):
    return json.dumps(tagged(value), sort_keys=True, allow_nan=False)


def replay(command, payload, count, source=None):
    with TemporaryDirectory(prefix="heartbeat-") as work:
        env = {"HOME": work, "TMPDIR": work, "TZ": "UTC", "LC_ALL": "C"}
        output = subprocess.check_output(command, input=payload, env=env, cwd=source or work, timeout=60)
    replies = decode(output)
    if not isinstance(replies, list) or len(replies) != count:
        raise ValueError(f"Expected {count} replies from {command[0]}")
    return replies


def compare(left, right, status, facts):
    code, mime, raw, receipt = left
    actual_code, actual_mime, actual_raw, actual_receipt = right
    if canonical([code, actual_code]) != canonical([status, status]):
        raise ValueError(f"Expected HTTP {status}, got Python {code}, Rust {actual_code}")
    if status != 200:
        if receipt is not None or [actual_mime, actual_raw, actual_receipt] != [None, "", None]:
            raise ValueError("Expected no receipt and an empty Rust rejection")
        return
    if mime != "application/json" or actual_mime != mime:
        raise ValueError(f"Expected JSON, got Python {mime}, Rust {actual_mime}")
    body = decode(raw)
    actual = decode(actual_raw)
    if body["status"] != "ok" or not isinstance(receipt, dict):
        raise ValueError("Missing successful reference body or receipt")
    for key, expected in facts.items():
        if key == "no_earnings":
            observed = "earnings" not in body
        elif key == "total_usd":
            observed = body["earnings"][key]
        elif key == "worker_id":
            observed = body[key]
        else:
            observed = receipt[key]
        if canonical(observed) != canonical(expected):
            raise ValueError(f"Reference {key} expected {expected!r}, got {observed!r}")
    for label, ref, candidate in (("body", body, actual), ("receipt", receipt, actual_receipt)):
        if canonical(ref) != canonical(candidate):
            raise ValueError(f"{label} differs: Python {ref!r}, Rust {candidate!r}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument(
        "--candidate", type=Path, default=HERE.parents[1] / "target/debug/cashpilot-heartbeat-http-replay"
    )
    args = parser.parse_args()
    source = args.source.resolve(strict=True)
    candidate = args.candidate.resolve(strict=True)
    verify(source)
    # Positive control: the comparison must tell these responses apart.
    for left, right in (("1.23460000000000001", "1.2346"), ("1.0", "1"), ("1", "true"), ("1e1", "10")):
        if canonical(decode(left)) == canonical(decode(right)):
            raise SystemExit(f"The comparison cannot tell {left} from {right}")
    if canonical(decode("1.23460")) != canonical(1.2346):
        raise SystemExit("The comparison splits equal decimals")
    steps = list(cases())
    payload = json.dumps(
        dict(
            first_worker_id=7,
            ui_version="3.1.4",
            account=dict(measured_usd={"grass": 0.0, "titan": None, "paid": 1.23456}, shared=["grass"]),
            requests=[step[1] for step in steps],
        ),
        allow_nan=False,
    ).encode()
    reference = replay([sys.executable, "-IB", HERE / "reference.py"], payload, len(steps), source)
    actual = replay([candidate], payload, len(steps))
    failures = 0
    matched_200 = 0
    for (label, _, status, facts), left, right in zip(steps, reference, actual, strict=True):
        try:
            compare(left, right, status, facts)
            if left[0] == 200:
                matched_200 += 1
        except (KeyError, TypeError, ValueError) as exc:
            failures += 1
            print(f"{label}: {exc}", file=sys.stderr)
    successes = sum(status == 200 for _, _, status, _ in steps)
    print(
        f"POST /api/workers/heartbeat against {PIN}: {len(steps)} probes, {successes} expected 200, {failures} failures"
    )
    if failures:
        raise SystemExit(1)
    if not matched_200:
        raise SystemExit("server POST /api/workers/heartbeat has no matched 2xx response")
    print(f"server POST /api/workers/heartbeat success=1 full=1 cases={len(reference)}/{len(steps)}")


if __name__ == "__main__":
    main()
