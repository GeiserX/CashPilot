"""Summarize one Linux run of the HTTP comparisons against the pinned routes."""

import argparse
import json
import re
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
SIDES = ("server", "worker")
RESULT = re.compile(
    r"((?:server|worker) [A-Z]+ /\S*) success=([01]) full=([01])"
    r"(?: cases=([0-9]+)/([0-9]+))?"
)


def inventory():
    routes = set()
    for line in (HERE.parent / "http/routes.jsonl").read_text().splitlines():
        (key,) = json.loads(line).keys()
        if key in routes or key.split()[0] not in SIDES:
            raise ValueError(f"Invalid or duplicate route: {key}")
        routes.add(key)
    return routes


def required():
    return Counter(
        line for line in (HERE / "required.txt").read_text().splitlines() if line and not line.startswith("#")
    )


def suite_results(directory, routes):
    """Validate each suite separately so duplicate probes cannot hide a skipped suite."""
    sections = (HERE / "required.txt").read_text().strip().split("\n\n")
    for section in sections:
        header, *keys = section.splitlines()
        path = directory / (header.removeprefix("# ") + ".txt")
        lines = path.read_text(encoding="utf-8").splitlines()
        observations(lines, routes, Counter(keys))
        yield from lines


def observations(lines, routes, expected):
    seen = Counter()
    success = set()
    incomplete = set()
    for number, line in enumerate(lines, 1):
        match = RESULT.fullmatch(line.rstrip("\r\n"))
        if not match:
            continue
        key, ok, full, selected, total = match.groups()
        if key not in routes:
            raise ValueError(f"Unknown operation on line {number}: {key}")
        if selected is not None:
            if not 0 < int(selected) <= int(total):
                raise ValueError(f"Invalid case counts on line {number}: {key}")
            if int(selected) != int(total):
                incomplete.add(key)
        seen[key] += 1
        if ok == "1":
            success.add(key)
        if full == "0":
            incomplete.add(key)

    missing = expected - seen
    if missing:
        raise ValueError("Missing comparison results:\n" + "\n".join(sorted(missing.elements())))
    if expected and seen - expected:
        raise ValueError("Unexpected or repeated results: " + ", ".join(sorted(seen - expected)))
    return set(seen), success, success - incomplete


def markdown(routes, observed, success, full):
    lines = [
        "## HTTP operation coverage",
        "",
        "| Side | Inventory | Matched path | Compared | Matched 2xx | Full |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    gaps = []
    for side in SIDES:
        keys = {key for key in routes if key.startswith(side + " ")}
        lines.append(
            f"| {side} | {len(keys)} | {len(keys)} | {len(keys & observed)} "
            f"| {len(keys & success)} | {len(keys & full)} |"
        )
        gaps.extend(["", f"### {side.capitalize()} operations without full coverage", ""])
        for key in sorted(keys - full):
            if key not in observed:
                reason = "no comparison result"
            elif key not in success:
                reason = "no matched 2xx"
            else:
                reason = "matched 2xx, incomplete comparison"
            gaps.append(f"- `{key}` — {reason}")
        if keys <= full:
            gaps.append("None.")
    lines.extend(
        [
            "",
            "Matched path counts dispatch checks. Full requires a matched 2xx and "
            "every reporting suite to match all recorded cases.",
        ]
    )
    return "\n".join(lines + gaps)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("stdout", type=Path, help="Directory containing one stdout file per suite")
    parser.add_argument(
        "--inventory-passed",
        action="store_true",
        required=True,
        help="Confirm both matched-path inventory tests passed in this run",
    )
    args = parser.parse_args(argv)
    try:
        routes = inventory()
        results = observations(suite_results(args.stdout, routes), routes, required())
    except (OSError, ValueError) as error:
        parser.error(str(error))
    print(markdown(routes, *results))


if __name__ == "__main__":
    main()
