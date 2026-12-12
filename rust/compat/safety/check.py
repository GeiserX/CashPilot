"""Check archived regression sources without importing, collecting or running them.

With no --revision, read the CashPilot worktree. A revision instead reads Git
blobs, ignoring local edits. Add --desktop-source to verify the separate Go
reference at its pinned revision. --list prints static selectors, including
platform-specific and opt-in tests. Success makes no claim about Rust parity.
"""

import argparse
import ast
import hashlib
import json
import re
import subprocess
import sys
from collections import Counter
from functools import lru_cache
from pathlib import Path

HERE = Path(__file__).resolve().parent
MANIFEST = HERE / "manifest.json"


def revision(value):
    if not re.fullmatch(r"[0-9a-fA-F]{7,40}", value):
        raise argparse.ArgumentTypeError("expected a Git commit SHA")
    return value


def reader(root, sha):
    @lru_cache(None)
    def read(path):
        if sha is None:
            return (root / path).read_bytes()
        return subprocess.run(
            ["git", "-C", str(root), "show", f"{sha}:{path}"],
            check=True,
            capture_output=True,
        ).stdout

    return read


def pytest_names(source, selector):
    path, _, scope = selector.partition("::")
    tree = ast.parse(source, filename=path)

    def visit(nodes, prefix=""):
        for node in nodes:
            if isinstance(node, ast.ClassDef) and node.name.startswith("Test"):
                yield from visit(node.body, prefix + node.name + "::")
            elif isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith("test_"):
                yield prefix + node.name

    return [
        f"{path}::{name}" for name in visit(tree.body) if not scope or name == scope or name.startswith(scope + "::")
    ]


def go_names(source, path):
    # Count declarations across build tags. Table rows and subtests are excluded.
    names = re.findall(rb"^func (Test[A-Z0-9_]\w*)\(\w+ \*testing\.T\)", source, re.M)
    package = "./" + str(Path(path).parent) if "/" in path else "."
    return [f"{package} -run '^{name.decode()}$'" for name in names]


def inspect_group(group, read, show):
    totals = Counter()
    errors = []
    for selector, (expected, digest) in group["sources"].items():
        path = selector.split("::")[0]
        try:
            source = read(path)
            if selector.startswith("tests/test_") and path.endswith(".py"):
                kind, names = "pytest functions", pytest_names(source, selector)
            elif path.endswith("_test.go"):
                kind, names = "Go tests", go_names(source, path)
            else:
                kind, names = "support files", []
        except (OSError, subprocess.CalledProcessError, SyntaxError) as exc:
            errors.append(f"{selector} unreadable ({type(exc).__name__})")
            continue
        if hashlib.sha256(source).hexdigest() != digest:
            errors.append(f"{selector} source changed")
        if len(names) != expected or len(set(names)) != len(names):
            errors.append(f"{selector} expected {expected} unique declarations, found {len(set(names))}")
        if names or expected:
            totals[kind] += len(names)
        else:
            totals["support files"] += 1
        if show:
            for name in names:
                print(f"  {name}" if kind == "pytest functions" else f"  {path}  {name}")
            if not names and not expected:
                print(f"  {path} (support only)")
    for path, passages in group["docs"].items():
        try:
            doc = " ".join(read(path).decode().split())
        except (OSError, subprocess.CalledProcessError, UnicodeError):
            errors.append(f"{path} unreadable")
            continue
        for passage in passages:
            if passage not in doc:
                errors.append(f"{path} missing {passage!r}")
    return totals, errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[3])
    parser.add_argument("--revision", type=revision, metavar="SHA")
    parser.add_argument("--desktop-source", type=Path, help="optional CashPilot-Desktop checkout")
    parser.add_argument("--desktop-revision", type=revision, metavar="SHA")
    parser.add_argument("--list", action="store_true", help="print individual static selectors")
    args = parser.parse_args()
    if args.desktop_revision and not args.desktop_source:
        parser.error("--desktop-revision requires --desktop-source")
    manifest = json.loads(MANIFEST.read_text(encoding="utf-8"))
    failed = False
    for repo, root, sha in (
        ("CashPilot", args.source, args.revision),
        ("CashPilot-Desktop", args.desktop_source, args.desktop_revision or manifest["CashPilot-Desktop"]["revision"]),
    ):
        baseline = manifest[repo]
        if root is None:
            print(f"{repo} {sha} skipped (no --desktop-source)")
            continue
        print(f"{repo} {sha or 'worktree'} against {baseline['revision']}", flush=True)
        read = reader(root, sha)
        counts = Counter()
        for area, group in baseline["groups"].items():
            if args.list:
                print(f"{area} — {group['accept']}")
            totals, errors = inspect_group(group, read, args.list)
            counts.update(totals)
            print(f"  {area}  " + ", ".join(f"{n} {k}" for k, n in totals.items()))
            for error in errors:
                print(f"{repo}/{area}  {error}", file=sys.stderr)
                failed = True
        print("  Total  " + ", ".join(f"{n} {k}" for k, n in counts.items()))
    print("Static declarations only. Parameterized totals, skips and test outcomes unknown.")
    print("Rust parity evidence pending for every group.")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
