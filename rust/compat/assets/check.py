#!/usr/bin/env python3
"""Compare CashPilot assets with reviewed fixtures or with a candidate tree."""

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
WEB = ("services", "app/i18n")
DESKTOP = ("services", "frontend/src/locales", "catalog-overlay", "i18n/source-hashes")


def digest(data):
    return hashlib.sha256(data).hexdigest()


def fingerprint(value):
    return digest(json.dumps(value, sort_keys=True, separators=(",", ":")).encode())


def read_tree(root, revision, folders):
    """Read raw bytes, including trailing whitespace. Never run code from a tree."""

    def git(*args):
        try:
            return subprocess.check_output(["git", "-C", str(root), *args], stderr=subprocess.PIPE)
        except subprocess.CalledProcessError:
            raise ValueError(f"git {args[0]} failed in {root} at {revision}") from None

    def included(name):
        suffix = ".json" if name.startswith(("app/", "frontend/", "i18n/")) else (".yml", ".yaml")
        return name.endswith(suffix)

    if not revision:
        files = {}
        for folder in folders:
            for path in (root / folder).rglob("*"):
                name = path.relative_to(root).as_posix()
                if included(name) and path.is_file():
                    files[name] = path.read_bytes()
        return files

    if not re.fullmatch(r"[0-9a-fA-F]{4,64}", revision):
        raise ValueError("revision must be a Git object ID")
    # git show concatenates blobs. Split by the recorded byte lengths so that
    # revision checks do not need a new Git process for each translation.
    entries = []
    for entry in git("ls-tree", "-rlz", revision, "--", *folders).split(b"\0"):
        if entry:
            meta, path = entry.split(b"\t", 1)
            name = path.decode()
            if included(name):
                entries.append((name, int(meta.split()[-1])))
    files = {}
    for start in range(0, len(entries), 64):
        batch = entries[start : start + 64]
        data = git("show", *(f"{revision}:{name}" for name, _ in batch))
        offset = 0
        for name, length in batch:
            files[name] = data[offset : offset + length]
            offset += length
        if offset != len(data):
            raise ValueError(f"unexpected git show length at {revision}")
    return files


# Preserve the per-language ICU tree, including nesting, exact selectors and
# occurrences of #. Comparing each locale to its own source allows CLDR variation.
ARG = re.compile(r"\{\s*([^\s,{}]+)\s*(?:\}|,\s*(plural|select)\s*,)")
CASE = re.compile(r"\s*([^\s,{}]+)\s*\{")
TOKEN = re.compile(r"'(?=['{}#])|[{}#]|\$\{[A-Za-z_]\w*\}")


def placeholders(text):
    pos = 0

    def message(nested):
        nonlocal pos
        result = []
        while match := TOKEN.search(text, pos):
            pos = match.end()
            token = match.group()
            if token == "'":
                end = text.find("'", pos)
                pos = len(text) if end == -1 else end + 1
            elif token == "}":
                if nested:
                    return result
                raise ValueError("unmatched format brace")
            elif token == "{":
                arg = ARG.match(text, pos - 1)
                if not arg:
                    raise ValueError("invalid format argument")
                pos = arg.end()
                name, kind = arg.groups()
                if kind is None:
                    result.append(name)
                    continue
                options = {}
                while case := CASE.match(text, pos):
                    pos = case.end()
                    if case[1] in options:
                        raise ValueError("duplicate selector")
                    options[case[1]] = message(True)
                end = re.compile(r"\s*\}").match(text, pos)
                if not end or "other" not in options:
                    raise ValueError("invalid plural/select options")
                pos = end.end()
                result.append([name, kind, options])
            elif token != "#" or nested:
                result.append(token)
        if nested:
            raise ValueError("unclosed format option")
        return result

    return message(False)


def unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result


def catalog_entries(raw):
    """Only the generated flat YAML dialect, with JSON-quoted scalar values."""
    key = None
    for number, line in enumerate(raw.decode().split("\n"), 1):
        if not line.strip() or line.startswith("#"):
            continue
        field, sep, value = line.partition(":")
        if field == "  source":
            continue  # covered by the file digest
        if field == "  text" and key:
            field, key = key, None
        elif key or not sep or not re.fullmatch(r"[\w.-]+", field):
            raise ValueError(f"unsupported catalog entry at line {number}")
        elif not value.strip():
            key = field
            continue
        # dump_yaml_string adds YAML's \x85 escape to otherwise JSON-quoted
        # strings. Consume escaped backslashes in pairs so a literal \\x85
        # stays literal. The byte digest still covers the unmodified file.
        scalar = re.sub(r"\\\\|\\x85", lambda m: r"\u0085" if m[0] == r"\x85" else m[0], value)
        yield field, json.loads(scalar)
    if key:
        raise ValueError("missing translation text")


def signatures(path, raw):
    entries = json.loads(raw, object_pairs_hook=unique) if path.endswith(".json") else unique(catalog_entries(raw))
    if not isinstance(entries, dict) or not entries:
        raise ValueError("expected a nonempty translation map")
    result = {}
    for key, entry in entries.items():
        text = entry.get("text") if isinstance(entry, dict) else entry
        if not isinstance(text, str):
            raise ValueError("missing translation string")
        try:
            result[key] = placeholders(text)
        except ValueError as error:
            raise ValueError(f"{key}: {error}") from None
    return result


def manifest(files):
    records = {}
    for path, raw in files.items():
        item = records[path] = {"bytes": digest(raw)}
        if path.startswith(("app/i18n/", "frontend/src/locales/", "services/_i18n/")):
            try:
                formats = signatures(path, raw)
            except ValueError as error:
                raise ValueError(f"{path}: {error}") from None
            item.update(
                keys=len(formats),
                key_set=fingerprint(sorted(formats)),
                formatted=sum(bool(args) for args in formats.values()),
                placeholders=fingerprint({k: v for k, v in formats.items() if v}),
            )
        elif path.startswith("services/") and not path.startswith("services/_"):
            # The file hash covers ALL YAML. These markers localize drift in
            # top-level referral blocks without recording a signup URL or code.
            referral = re.search(rb"(?m)^referral:[^\n]*\n(?:[ \t][^\n]*\n|\r?\n)*", raw + b"\n")
            if referral:
                item["referral"] = digest(referral[0].rstrip(b"\r\n"))
            if re.search(rb"(?m)^  image:.*@sha256:[0-9a-f]{64}", raw):
                item["image_pin"] = True
    return records


def compare(label, expected, actual, source, candidate):
    drift = 0
    for path in sorted(expected.keys() | actual.keys()):
        if expected.get(path) == actual.get(path):
            continue
        drift += 1
        if path not in expected:
            detail = "added"
        elif path not in actual:
            detail = "missing"
        else:
            before, after = expected[path], actual[path]
            fields = [key for key in sorted(before.keys() | after.keys()) if before.get(key) != after.get(key)]
            detail = "changed " + ", ".join(fields)
            if candidate is not None and ("key_set" in fields or "placeholders" in fields):
                old = signatures(path, source[path])
                new = signatures(path, candidate[path])
                changes = [k for k in sorted(old.keys() | new.keys()) if old.get(k) != new.get(k)]
                detail += " (first affected keys " + ", ".join(changes[:5]) + ")"
        print(f"{label} {path}: {detail}", file=sys.stderr)
    return drift


def check(label, root, revision, candidate, snapshot):
    folders = WEB if label == "web" else DESKTOP
    source = read_tree(root, revision, folders)
    actual = manifest(source)
    if snapshot or candidate is not None:
        for folder in (*folders, "services/_i18n"):
            if not any(p.startswith(folder + "/") for p in actual):
                raise ValueError(f"missing {folder} in {root}")
    if snapshot:
        print(json.dumps(actual, indent=2, sort_keys=True))
        return 0
    if candidate is None:
        expected = json.loads((HERE / f"{label}.json").read_bytes(), object_pairs_hook=unique)
        drift = compare(label, expected, actual, source, None)
    else:
        other = read_tree(candidate, None, folders)
        drift = compare(label, actual, manifest(other), source, other)
    print(
        f"{label}: {len(actual)} source files, {sum('referral' in r for r in actual.values())} "
        f"referral blocks, {sum('image_pin' in r for r in actual.values())} pinned images, "
        f"{sum(r.get('keys', 0) for r in actual.values())} translation entries, {drift} differences"
    )
    return drift


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[3], help="CashPilot root")
    parser.add_argument("--revision", metavar="SHA", help="read CashPilot from Git")
    parser.add_argument("--candidate", type=Path, help="compare this tree to source instead of checking web.json")
    parser.add_argument("--desktop", type=Path, help="also check a CashPilot-Desktop root")
    parser.add_argument("--desktop-revision", metavar="SHA")
    parser.add_argument("--desktop-candidate", type=Path, help="compare this tree to Desktop instead of desktop.json")
    parser.add_argument("--snapshot", choices=["web", "desktop"], help="print one proposed fixture to stdout")
    args = parser.parse_args()
    if (args.desktop_revision or args.desktop_candidate or args.snapshot == "desktop") and not args.desktop:
        parser.error("Desktop options require --desktop")
    if args.snapshot and (args.candidate or args.desktop_candidate):
        parser.error("snapshot and candidate modes are mutually exclusive")
    try:
        drift = 0
        if args.snapshot != "desktop":
            drift += check("web", args.source, args.revision, args.candidate, args.snapshot)
        if args.desktop and args.snapshot != "web":
            drift += check("desktop", args.desktop, args.desktop_revision, args.desktop_candidate, args.snapshot)
        return int(bool(drift))
    except (OSError, ValueError, RecursionError) as error:
        print(f"asset check failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
