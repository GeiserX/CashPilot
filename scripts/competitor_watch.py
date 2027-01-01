"""Watch the rival projects' catalogues for providers CashPilot does not list.

Five open projects start several earning apps in Docker. When one of them adds
a provider, that is the earliest public sign that the provider is worth a look.
This reads each rival's catalogue file at the commit it resolves, compares it
with services/, and opens one GitHub issue per provider we lack. The weekly
workflow never writes to the repository (only --write, run by a person,
rewrites the overlap page), and nothing here touches CashPilot-Desktop's
catalogue sync.

What it reads (one source per rival, the same files docs/comparison.md counts):

    money4band          config/catalog/supported/*.json  (one file per app)
    income-generator    apps.json names, plus the service names of compose/*.yml
    InternetIncome      the "# Starting ... container" blocks of internetIncome.sh
    CashFactory         the services of docker-compose.yml
    HA add-ons          top-level folders with a config.yaml or config.json

Every rival name is folded to lowercase letters and digits and looked up in
scripts/competitor_aliases.yml, then in our own slugs and names. A name found
nowhere is a NEW provider: one issue, labelled competitor-watch, with a hidden
marker so the next run finds it (open or closed) and never opens a second one.
A name the alias file marks as dead, refused or held is shown in the table and
raises nothing.

Usage:
    python scripts/competitor_watch.py                 report and open issues (needs GITHUB_TOKEN)
    python scripts/competitor_watch.py --dry-run       report what it would open, open nothing
    python scripts/competitor_watch.py --fixtures DIR  read rival files from DIR/<rival>/<path>; always a dry run,
                                                       it never opens an issue
    python scripts/competitor_watch.py --write         also rewrite docs/research/competitor-overlap.md (only
                                                       when every rival was read)

Exit 0 when the run worked, whatever it found; 1 when a rival could not be read.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import sys
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
ALIASES = ROOT / "scripts" / "competitor_aliases.yml"
OVERLAP_DOC = ROOT / "docs" / "research" / "competitor-overlap.md"
API = "https://api.github.com"
REPO = os.environ.get("GITHUB_REPOSITORY", "GeiserX/CashPilot")
LABEL = "competitor-watch"
MARKER = "<!-- competitor-watch:{key} -->"
# Only on a line of its own, as issue_body writes it: a sentence that quotes a
# marker is not a record that the watcher raised the provider. Text a person
# adds below the marker keeps it counting.
MARKER_RE = re.compile(r"^<!-- competitor-watch:([a-z0-9]+) -->[ \t]*\r?$", re.MULTILINE)
TITLE = "Rival catalogue ships {label}, which CashPilotClub does not list"
TITLE_RE = re.compile(r"Rival catalogue ships (.+), which CashPilotClub does not list$")
USER_AGENT = "cashpilot-competitor-watch"


@dataclass(frozen=True)
class Rival:
    key: str
    title: str
    repo: str
    source: str  # the path read, for the table link


RIVALS = (
    Rival("m4b", "money4band", "MRColorR/money4band", "config/catalog/supported"),
    Rival("igm", "income-generator", "XternA/income-generator", "apps.json"),
    Rival("ii", "InternetIncome", "engageub/InternetIncome", "internetIncome.sh"),
    Rival("cf", "CashFactory", "OlivierGaland/CashFactory", "docker-compose.yml"),
    Rival("ha", "HA add-ons", "bvlinsky/home-assistant-passive-income", ""),
)


def fold(name: str) -> str:
    """A rival's label folded to lowercase letters and digits.

    Accents are dropped first (NFKD), so "Grâss" is "grass". A label with no
    ASCII letter or digit at all (a name in another script) gets a short hash,
    so it is still raised instead of vanishing."""
    ascii_name = unicodedata.normalize("NFKD", name).encode("ascii", "ignore").decode()
    key = re.sub(r"[^a-z0-9]", "", ascii_name.lower())
    if key or not name.strip():
        return key
    return "u" + hashlib.sha256(name.strip().lower().encode()).hexdigest()[:12]


# --------------------------------------------------------------------------- reading


class Source:
    """Where rival files come from: GitHub at a resolved commit, or a fixture folder."""

    def sha(self, rival: Rival) -> str:
        raise NotImplementedError

    def text(self, rival: Rival, sha: str, path: str) -> str:
        raise NotImplementedError

    def listdir(self, rival: Rival, sha: str, path: str) -> list[tuple[str, str]]:
        """(name, "file" or "dir") for each entry of a folder."""
        raise NotImplementedError


class GitHubSource(Source):
    """Two API calls per rival (the commit, then its whole file tree); file
    contents come from raw.githubusercontent.com at that commit."""

    def __init__(self, token: str | None):
        self.token = token
        self._trees: dict[tuple[str, str], dict[str, str]] = {}

    def _fetch(self, url: str, api: bool = True) -> bytes:
        request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        if api:
            request.add_header("Accept", "application/vnd.github+json")
            if self.token:
                request.add_header("Authorization", f"Bearer {self.token}")
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read()

    def sha(self, rival: Rival) -> str:
        return str(json.loads(self._fetch(f"{API}/repos/{rival.repo}/commits/HEAD"))["sha"])

    def _tree(self, rival: Rival, sha: str) -> dict[str, str]:
        if (rival.repo, sha) not in self._trees:
            data = json.loads(self._fetch(f"{API}/repos/{rival.repo}/git/trees/{sha}?recursive=1"))
            if data.get("truncated"):
                raise ValueError("the file tree is too large to read in one call")
            self._trees[(rival.repo, sha)] = {item["path"]: item["type"] for item in data["tree"]}
        return self._trees[(rival.repo, sha)]

    def text(self, rival: Rival, sha: str, path: str) -> str:
        quoted = urllib.parse.quote(path)
        return self._fetch(f"https://raw.githubusercontent.com/{rival.repo}/{sha}/{quoted}", api=False).decode(
            "utf-8", "replace"
        )

    def listdir(self, rival: Rival, sha: str, path: str) -> list[tuple[str, str]]:
        prefix = f"{path.strip('/')}/" if path.strip("/") else ""
        out = []
        for item, kind in self._tree(rival, sha).items():
            if item.startswith(prefix) and "/" not in item[len(prefix) :]:
                out.append((item[len(prefix) :], "dir" if kind == "tree" else "file"))
        return sorted(out)


class FixtureSource(Source):
    """DIR/<rival key>/<path>; DIR/<rival key>/SHA holds the commit to report."""

    def __init__(self, root: pathlib.Path):
        self.root = root

    def sha(self, rival: Rival) -> str:
        marker = self.root / rival.key / "SHA"
        return marker.read_text(encoding="utf-8").strip() if marker.exists() else "0" * 40

    def text(self, rival: Rival, sha: str, path: str) -> str:
        return (self.root / rival.key / path).read_text(encoding="utf-8")

    def listdir(self, rival: Rival, sha: str, path: str) -> list[tuple[str, str]]:
        folder = self.root / rival.key / path
        return sorted((p.name, "dir" if p.is_dir() else "file") for p in folder.iterdir() if p.name != "SHA")


class _ComposeLoader(yaml.SafeLoader):
    """Compose files use Docker's own tags (!override, !reset); only the keys matter here."""


_ComposeLoader.add_multi_constructor("!", lambda loader, suffix, node: None)


def _compose_services(text: str) -> list[str]:
    data = yaml.load(text, Loader=_ComposeLoader) or {}  # noqa: S506 - a SafeLoader subclass
    services = data.get("services") if isinstance(data, dict) else None
    if not isinstance(services, dict):
        return []
    odd = [key for key in services if not isinstance(key, str)]
    if odd:
        raise ValueError(f"a compose service name is not a string ({odd[0]!r}); its layout changed")
    return list(services)


def read_rival(rival: Rival, source: Source) -> tuple[str, list[str]]:
    """The commit read and the provider labels the rival ships, as written there."""
    sha = source.sha(rival)
    names: list[str] = []
    if rival.key == "m4b":
        names = [n.rsplit(".", 1)[0] for n, kind in source.listdir(rival, sha, rival.source) if n.endswith(".json")]
    elif rival.key == "igm":
        apps = json.loads(source.text(rival, sha, "apps.json"))
        if not isinstance(apps, list):
            raise ValueError("apps.json is not a list of apps; its layout changed")
        names = [str(app["name"]) for app in apps if isinstance(app, dict) and app.get("name")]
        if not names:
            raise ValueError("apps.json gave no app name; its layout changed")
        composed: list[str] = []
        for name, kind in source.listdir(rival, sha, "compose"):
            if kind == "file" and name.endswith((".yml", ".yaml")):
                composed += _compose_services(source.text(rival, sha, f"compose/{name}"))
        if not composed:
            raise ValueError("compose/*.yml gave no service; its layout changed")
        names += composed
    elif rival.key == "ii":
        script = source.text(rival, sha, rival.source)
        names = re.findall(r"#\s*Starting\s+(.+?)\s+containers?\b", script)
    elif rival.key == "cf":
        names = _compose_services(source.text(rival, sha, rival.source))
    elif rival.key == "ha":
        for name, kind in source.listdir(rival, sha, ""):
            if kind != "dir" or name.startswith("."):
                continue
            files = {n for n, _ in source.listdir(rival, sha, name)}
            if files & {"config.yaml", "config.yml", "config.json"}:
                names.append(name)
    return sha, names


# --------------------------------------------------------------------------- matching


@dataclass
class Catalog:
    slugs: dict[str, str]  # folded slug or name -> slug
    status: dict[str, str]  # slug -> status
    names: dict[str, str] = field(default_factory=dict)  # slug -> name


def load_catalog(services_dir: pathlib.Path) -> Catalog:
    # A mistyped path would read as an empty catalogue and raise every provider.
    if not services_dir.is_dir():
        raise ValueError(f"{services_dir} is not a catalogue folder")
    slugs: dict[str, str] = {}
    status: dict[str, str] = {}
    names: dict[str, str] = {}
    for path in sorted(services_dir.glob("*/*.yml")):
        if path.parent.name.startswith("_"):
            continue
        data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        slug = str(data.get("slug") or path.stem)
        status[slug] = str(data.get("status") or "")
        names[slug] = str(data.get("name") or slug)
        for label in (slug, str(data.get("name") or "")):
            if fold(label):
                slugs.setdefault(fold(label), slug)
    return Catalog(slugs, status, names)


def load_aliases(path: pathlib.Path = ALIASES) -> dict:
    data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
    return {
        # A label may name several of ours (one container running two providers).
        "same": {
            fold(k): [str(x) for x in v] if isinstance(v, list) else [str(v)]
            for k, v in (data.get("same_as") or {}).items()
        },
        "known": {fold(k): str(v) for k, v in (data.get("known") or {}).items()},
        "ignore": {fold(k) for k in (data.get("not_providers") or [])},
    }


@dataclass
class Finding:
    key: str  # the folded name, the issue marker
    label: str  # as a rival writes it
    rivals: dict[str, str] = field(default_factory=dict)  # rival key -> label there
    ours: str | None = None  # our slug
    known: str | None = None  # why it is not listed, from the alias file


def classify(rival_names: dict[str, list[str]], catalog: Catalog, aliases: dict) -> dict[str, Finding]:
    """Group every rival label under one key and say what it is to us."""
    findings: dict[str, Finding] = {}
    for rival_key, names in rival_names.items():
        for label in names:
            key = fold(label)
            if not key or key in aliases["ignore"]:
                continue
            for target in aliases["same"].get(key, [key]):
                target = fold(target)
                ours = catalog.slugs.get(target)
                if ours:
                    # Rivals spell one provider several ways (MYSTNODE, Mysterium):
                    # every spelling of one of ours is one row.
                    target = fold(ours)
                item = findings.setdefault(target, Finding(key=target, label=label, ours=ours))
                item.rivals.setdefault(rival_key, label)
                if item.ours is None:
                    item.known = aliases["known"].get(target)
    return findings


def providers_only(labels: list[str], aliases: dict) -> list[str]:
    """The labels that are providers, without proxies, updaters and dashboards."""
    return [label for label in labels if fold(label) and fold(label) not in aliases["ignore"]]


def new_providers(findings: dict[str, Finding]) -> list[Finding]:
    return sorted((f for f in findings.values() if f.ours is None and f.known is None), key=lambda f: f.key)


# --------------------------------------------------------------------------- output


def _cell(text: str) -> str:
    """Text a rival wrote, safe inside one Markdown table cell."""
    return " ".join(text.split()).replace("|", "\\|")


def overlap_table(findings: dict[str, Finding], shas: dict[str, str], catalog: Catalog) -> str:
    rivals = [r for r in RIVALS if r.key in shas]
    lines = [
        "<!-- Generated by scripts/competitor_watch.py --write. Do not edit by hand. -->",
        "# Rival catalogues",
        "",
        "Which providers each rival project starts, read from its catalogue file at the commit linked in",
        "the header. ✓ = it ships the provider, blank = it does not. The CashPilotClub column is our catalogue",
        "status. The weekly `competitor-watch` workflow rebuilds this table in its run summary and opens an",
        "issue for any provider a rival adds that we have not looked at. This copy changes only when a person",
        "runs `python scripts/competitor_watch.py --dry-run --write` and commits the result.",
        "",
        "| Provider | CashPilotClub | "
        + " | ".join(f"[{r.title}](https://github.com/{r.repo}/tree/{shas[r.key]}) `{shas[r.key][:7]}`" for r in rivals)
        + " |",
        "|---|---|" + "---|" * len(rivals),
    ]

    def name(item: Finding) -> str:
        return catalog.names.get(item.ours, item.ours) if item.ours else item.label

    for item in sorted(findings.values(), key=lambda f: name(f).lower()):
        if item.ours:
            ours = catalog.status.get(item.ours, "") or "listed"
        elif item.known:
            ours = f"not listed: {item.known}"
        else:
            ours = "**new: not reviewed**"
        cells = ["✓" if r.key in item.rivals else "" for r in rivals]
        lines.append(f"| {_cell(name(item))} | {_cell(ours)} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


def issue_body(item: Finding, shas: dict[str, str]) -> str:
    where = []
    for rival in RIVALS:
        if rival.key in item.rivals:
            path = rival.source or ""
            url = f"https://github.com/{rival.repo}/tree/{shas[rival.key]}/{path}".rstrip("/")
            where.append(f"- {rival.title}: `{item.rivals[rival.key]}` ([at {shas[rival.key][:7]}]({url}))")
    return "\n".join(
        [
            f"A rival project now starts **{item.label}**, and the CashPilotClub catalogue has no entry for it.",
            "",
            *where,
            "",
            "Before it can be added: is it alive and does it pay (a recent payout report), who runs it, what its",
            "terms say about VMs, proxies and multiple accounts, and whether it runs a referral programme.",
            "Start an entry with `cargo run --locked --quiet --manifest-path rust/Cargo.toml -p cashpilot-tools-catalog -- new-service <category> <slug> --name ...`. If it should",
            "never be listed, add it under `known:` in `scripts/competitor_aliases.yml` with the reason,",
            "and close this issue.",
            "",
            "Opened by the weekly competitor-watch workflow. It opens one issue per provider, ever.",
            "",
            MARKER.format(key=item.key),
        ]
    )


# --------------------------------------------------------------------------- issues


class Issues:
    def __init__(self, token: str, repo: str = REPO):
        self.token, self.repo = token, repo

    def _call(self, method: str, url: str, payload: dict | None = None) -> object:
        data = json.dumps(payload).encode() if payload is not None else None
        request = urllib.request.Request(url, data=data, method=method)
        request.add_header("Authorization", f"Bearer {self.token}")
        request.add_header("Accept", "application/vnd.github+json")
        request.add_header("User-Agent", USER_AGENT)
        if data is not None:
            request.add_header("Content-Type", "application/json")
        with urllib.request.urlopen(request, timeout=30) as response:
            body = response.read()
            return json.loads(body) if body else None

    def opened_keys(self) -> set[str]:
        """Every provider the watcher ever raised, open or closed.

        It reads every issue, not only the labelled ones, so taking the label
        off does not bring the provider back. A provider counts when the body
        still has its marker or the title is still the one the watcher wrote."""
        keys: set[str] = set()
        page = 1
        while True:
            url = f"{API}/repos/{self.repo}/issues?state=all&per_page=100&page={page}"
            batch = self._call("GET", url)
            if not batch:
                return keys
            for issue in batch:
                if "pull_request" in issue:
                    continue
                keys.update(MARKER_RE.findall(issue.get("body") or ""))
                title = TITLE_RE.match(issue.get("title") or "")
                if title:
                    keys.add(fold(title.group(1)))
            page += 1

    def ensure_label(self) -> None:
        try:
            self._call("GET", f"{API}/repos/{self.repo}/labels/{LABEL}")
        except urllib.error.HTTPError as exc:
            if exc.code != 404:
                raise
            self._call(
                "POST",
                f"{API}/repos/{self.repo}/labels",
                {"name": LABEL, "color": "c5def5", "description": "A rival catalogue ships a provider we lack"},
            )

    def open(self, title: str, body: str) -> str:
        issue = self._call("POST", f"{API}/repos/{self.repo}/issues", {"title": title, "body": body, "labels": [LABEL]})
        return str(issue["html_url"])


def decide(new: list[Finding], already: set[str]) -> list[Finding]:
    """The providers that get an issue now: new, and never opened before."""
    return [item for item in new if item.key not in already]


# --------------------------------------------------------------------------- main


def run(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dry-run", action="store_true", help="print what would be opened, open nothing")
    parser.add_argument("--fixtures", type=pathlib.Path, help="read rival files from this folder")
    parser.add_argument(
        "--issues-from", type=pathlib.Path, help="JSON list of keys already opened (tests; never with a live run)"
    )
    parser.add_argument("--services", type=pathlib.Path, default=ROOT / "services")
    parser.add_argument("--aliases", type=pathlib.Path, default=ALIASES)
    parser.add_argument("--write", action="store_true", help=f"rewrite {OVERLAP_DOC.relative_to(ROOT)}")
    parser.add_argument("--summary", type=pathlib.Path, default=os.environ.get("GITHUB_STEP_SUMMARY") or None)
    args = parser.parse_args(argv)
    if args.issues_from and not (args.fixtures or args.dry_run):
        # A live run must read the real issue history, or it could open a
        # provider a second time.
        parser.error("--issues-from only goes with --fixtures or --dry-run")
    if not args.services.is_dir():
        parser.error(f"--services {args.services} is not a catalogue folder")

    token = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    source: Source = FixtureSource(args.fixtures) if args.fixtures else GitHubSource(token)
    dry_run = args.dry_run or bool(args.fixtures)

    shas: dict[str, str] = {}
    names: dict[str, list[str]] = {}
    failed: list[str] = []
    aliases = load_aliases(args.aliases)
    for rival in RIVALS:
        try:
            shas[rival.key], names[rival.key] = read_rival(rival, source)
        except (OSError, urllib.error.URLError, KeyError, ValueError, yaml.YAMLError) as exc:
            failed.append(f"{rival.title} ({rival.repo}): {exc}")
        else:
            if not providers_only(names[rival.key], aliases):
                failed.append(f"{rival.title} ({rival.repo}): read no provider at all; its file layout changed")

    catalog = load_catalog(args.services)
    findings = classify(names, catalog, aliases)
    table = overlap_table(findings, shas, catalog)
    new = new_providers(findings)

    if args.issues_from:
        already = set(json.loads(args.issues_from.read_text(encoding="utf-8")))
    elif args.fixtures:
        already = set()  # a fixture run never reaches GitHub
    elif token:
        already = Issues(token).opened_keys()  # a read: a dry run also says what is already raised
    elif dry_run:
        already = set()
    else:
        print("GITHUB_TOKEN is not set; run with --dry-run to only report.", file=sys.stderr)
        return 1
    to_open = decide(new, already)

    report = [table, ""]
    for line in failed:
        report.append(f"- Could not read {line}")
    for item in new:
        state = "OPEN ISSUE" if item in to_open else "already raised"
        report.append(f"- {state}: {item.label} ({', '.join(sorted(item.rivals))})")
    if not new and not failed:
        report.append("- Every provider the rivals ship is listed by us or recorded as known.")
    text = "\n".join(report) + "\n"
    print(text)
    if args.summary and str(args.summary) not in ("", "."):
        with open(args.summary, "a", encoding="utf-8") as fh:
            fh.write(text)
    if args.write and failed:
        print(f"Not rewriting {OVERLAP_DOC.relative_to(ROOT)}: a rival could not be read.", file=sys.stderr)
    elif args.write:
        OVERLAP_DOC.write_text(table, encoding="utf-8")

    if to_open and not dry_run:
        issues = Issues(token)
        issues.ensure_label()
        for item in to_open:
            title = TITLE.format(label=item.label)
            print(f"Opened {issues.open(title, issue_body(item, shas))}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(run())
