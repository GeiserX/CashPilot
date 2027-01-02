"""Check that every catalog entry carries the facts a new provider must have.

The app's loader (app/catalog.py) checks shapes: a malformed entry is dropped
so the UI still starts. It does not ask whether an entry was researched: an
entry could ship with a floating image, a bare sign-up link while the provider
runs a referral programme, or no record of whether its terms ban virtual
machines. Each of those has cost something before: an image that moved under
us, months of unattributed sign-ups, a provider that bans VMs placed in one.

The intake rules (all of them, for every entry not in the baseline):

    image       docker.image and every docker.image_by_arch value pinned by
                @sha256 digest (a semver tag in front is welcome), never
                :latest, and docker.platforms filled in when there is an image
    referral    referral.program says true or false (absent means nobody
                checked); true needs referral.code and referral.signup_url
    terms       terms.url (https), terms.checked (YYYY-MM-DD) and terms.vm,
                the VM verdict: allowed | refused | ambiguous. refused and
                ambiguous need terms.vm_quote, the clause itself
    facts       website (https), cashout.method, payout.model, disclosure
                with sells and third_party_traffic, platforms, and a rating
                when the entry is active or beta
    guide       docs/guides/<slug>.md exists
    scaffold    no "TODO(scaffold)" left anywhere in the file

Three rules hold for every entry, baseline or not: a live (active or beta)
image is never floating or :latest, a terms block, wherever it appears, has
the shape above, and a browser_extension block has the shape of
services/_schema.yml, with real booleans and its terms page and date. The app
takes a wrong value there as the strict one; this keeps it from shipping.

A new entry is active or beta: a dead or dropped provider is never added. A
provider admitted earlier may later be retired (broken, dead or dropped) and
keeps the rest of its record. Telling the two apart needs the tree before the
change, so CI passes --base: an entry whose slug has no file there is new.
Without --base, a retired entry counts as one retired after admission.

The baseline (scripts/catalog_intake_baseline.txt) lists the entries that
predate these rules. It may only shrink: an entry on it that now passes every
rule fails the check until it is taken off, so an entry once fixed stays fixed.

Usage: python scripts/check_catalog_intake.py [--services DIR] [--baseline FILE] [--base REF]
Exit 1 on any finding.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import subprocess
import sys
from datetime import date

import yaml

ROOT = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from referral_check import (  # noqa: E402  (one rule for both checks)
    code_attributes_url,
    is_https_url,
    placeholder_problems,
)

BASELINE = ROOT / "scripts" / "catalog_intake_baseline.txt"

LIVE_STATUSES = {"active", "beta"}
RETIRED_STATUSES = {"broken", "dead", "dropped"}  # app/catalog.py _VALID_STATUSES
VM_VERDICTS = {"allowed", "refused", "ambiguous"}
TERMS_KEYS = {"url", "checked", "vm", "vm_quote"}
EXTENSION_KEYS = {"chrome_id", "terms", "one_per_household", "home_connection_only", "sign_in"}
EXTENSION_STATES = {"allows_servers", "not_addressed"}
CASHOUT_METHODS = {"redirect", "api", "manual", "auto"}  # services/_schema.yml
PAYOUT_MODELS = {"external", "internal", "minted", "unknown"}
SCAFFOLD_MARK = "TODO(scaffold)"
# One os/arch[/variant] per item, as `docker manifest inspect` lists them.
PLATFORM = re.compile(r"linux/[a-z0-9]+(?:/v[0-9]+)?")

#: A digest-pinned reference: anything, then @sha256: and 64 hex digits.
_DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")


def _iso_date(value: object) -> bool:
    if not isinstance(value, str) or not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", value):
        return False
    try:
        date.fromisoformat(value)
    except ValueError:
        return False
    return True


def _text(value: object) -> bool:
    return isinstance(value, str) and bool(value.strip())


def image_problem(ref: object, *, refuse_latest: bool = True) -> str | None:
    """Why an image reference is not pinned, or None when it is.

    A digest pins the image whatever the tag says, so the entries that predate
    these rules keep a ``:latest@sha256:`` reference. A new one names a semver
    tag, or no tag at all (``name@sha256:...``) when the image publishes none.
    """
    if ref is None or ref == "":
        return None  # no image: an app, extension or self-managed entry
    if not isinstance(ref, str) or not ref.strip():
        return f"{ref!r} is not an image reference"
    name = ref.split("@", 1)[0]
    # The tag is what follows the last colon after the last slash (a registry
    # host may carry a port: registry:5000/name).
    tag = name.rsplit("/", 1)[-1].partition(":")[2]
    if tag.lower() == "latest" and refuse_latest:
        return (
            f"{ref!r} uses :latest; pin a semver tag and its @sha256 digest, "
            "or the bare digest (name@sha256:...) when the image has no version tags"
        )
    if not _DIGEST.search(ref):
        return f"{ref!r} is not pinned by @sha256 digest"
    return None


def image_findings(data: dict, *, refuse_latest: bool = True) -> list[str]:
    docker = data.get("docker") or {}
    if not isinstance(docker, dict):
        return ["docker must be a mapping"]
    out = []
    refs = [("docker.image", docker.get("image"))]
    by_arch = docker.get("image_by_arch") or {}
    if isinstance(by_arch, dict):
        refs += [(f"docker.image_by_arch.{arch}", ref) for arch, ref in by_arch.items()]
    for where, ref in refs:
        problem = image_problem(ref, refuse_latest=refuse_latest)
        if problem:
            out.append(f"{where}: {problem}")
    return out


def terms_findings(terms: object) -> list[str]:
    """The shape of a terms block. Absent is not a shape error (see intake)."""
    if terms is None:
        return []
    if not isinstance(terms, dict):
        return ["terms must be a mapping"]
    out = []
    unknown = sorted(str(k) for k in terms if k not in TERMS_KEYS)
    if unknown:
        out.append(f"terms has unknown keys {unknown}; it takes {sorted(TERMS_KEYS)}")
    if not is_https_url(terms.get("url")):
        out.append("terms.url must be the provider's own https:// terms page")
    if not _iso_date(terms.get("checked")):
        out.append('terms.checked must be the quoted date the terms were read, "YYYY-MM-DD"')
    vm = terms.get("vm")
    if vm not in VM_VERDICTS:
        out.append(f"terms.vm must be one of {sorted(VM_VERDICTS)}, got {vm!r}")
    elif vm in {"refused", "ambiguous"} and not _text(terms.get("vm_quote")):
        out.append(f"terms.vm is {vm}: quote the clause in terms.vm_quote")
    if "vm_quote" in terms and not _text(terms.get("vm_quote")):
        out.append("terms.vm_quote, when present, must be the clause as text")
    return out


def extension_findings(data: dict) -> list[str]:
    """The browser_extension block: the page warns and the server refuses by it."""
    if "browser_extension" not in data:
        return []
    block = data["browser_extension"]
    if not isinstance(block, dict):
        return ["browser_extension must be a mapping"]
    out = []

    def keys(where: str, node: dict, allowed: set[str]) -> None:
        unknown = sorted(str(k) for k in node if k not in allowed)
        if unknown:
            out.append(f"{where} has unknown keys {unknown}; it takes {sorted(allowed)}")

    keys("browser_extension", block, EXTENSION_KEYS)
    if not (isinstance(block.get("chrome_id"), str) and re.fullmatch(r"[a-p]{32}", block["chrome_id"])):
        out.append("browser_extension.chrome_id must be the 32 letters a to p of its Chrome Web Store page")
    terms = block.get("terms")
    if not isinstance(terms, dict):
        out.append("browser_extension.terms must say state, source and checked_on")
    else:
        keys("browser_extension.terms", terms, {"state", "source", "checked_on"})
        if terms.get("state") not in EXTENSION_STATES:
            out.append(
                f"browser_extension.terms.state must be one of {sorted(EXTENSION_STATES)}, got {terms.get('state')!r}"
            )
        if not is_https_url(terms.get("source")):
            out.append("browser_extension.terms.source must be the https:// page that was read")
        if not _iso_date(terms.get("checked_on")):
            out.append('browser_extension.terms.checked_on must be the quoted date it was read, "YYYY-MM-DD"')
    for name in ("one_per_household", "home_connection_only"):
        if name in block and not isinstance(block[name], bool):
            out.append(f"browser_extension.{name} must be true or false without quotes, got {block[name]!r}")
    allows = isinstance(terms, dict) and terms.get("state") == "allows_servers"
    if not allows and block.get("one_per_household") is not True:
        out.append("browser_extension.one_per_household must be true: the terms do not allow servers")
    if "sign_in" in block:
        sign_in = block["sign_in"]
        if not isinstance(sign_in, dict) or not _text(sign_in.get("key")):
            out.append("browser_extension.sign_in must name the key that holds the sign-in")
        else:
            keys("browser_extension.sign_in", sign_in, {"key", "field"})
            if "field" in sign_in and not _text(sign_in["field"]):
                out.append("browser_extension.sign_in.field, when present, must be text")
    if data.get("status") not in LIVE_STATUSES:
        out.append("browser_extension is only for an active or beta entry")
    platforms = data.get("platforms")
    if not isinstance(platforms, list) or "browser-extension" not in platforms:
        out.append("platforms must list browser-extension, because the entry has a browser_extension block")
    return out


def intake_findings(data: dict, guides_dir: pathlib.Path, *, new: bool = True) -> list[str]:
    """Every rule a new entry must pass. With new=False the entry was admitted
    before, so it may since have been retired."""
    out = list(image_findings(data))
    docker = data.get("docker") if isinstance(data.get("docker"), dict) else {}
    if (docker.get("image") or docker.get("image_by_arch")) and not docker.get("platforms"):
        out.append("docker.platforms must list what the registry publishes for the image")
    elif (docker.get("image") or docker.get("image_by_arch")) and not isinstance(docker.get("platforms"), list):
        out.append("docker.platforms must be a list, one platform per item")
    elif docker.get("image") or docker.get("image_by_arch"):
        odd = [p for p in docker.get("platforms") if not (isinstance(p, str) and PLATFORM.fullmatch(p))]
        if odd:
            out.append(f"docker.platforms has {odd[0]!r}: one platform per item, such as linux/amd64 or linux/arm/v7")

    ref = data.get("referral") or {}
    if not isinstance(ref, dict):
        out.append("referral must be a mapping")
        ref = {}
    out += placeholder_problems(ref)
    program = ref.get("program")
    if program is not True and program is not False:
        out.append("referral.program must say true or false: check whether the provider runs a referral programme")
    elif program is True and not (_text(ref.get("code")) and _text(ref.get("signup_url"))):
        out.append(
            "referral.program is true but referral.code or referral.signup_url is missing: "
            "a bare sign-up link pays nobody, so get the code before the entry ships"
        )
    elif program is True:
        if not is_https_url(ref.get("signup_url")):
            out.append("referral.signup_url must be an https:// link")
        elif not code_attributes_url(str(ref.get("code")), str(ref.get("signup_url"))):
            out.append(
                "referral.code must sit in referral.signup_url (a query value, a bare query key or a path segment)"
            )
    elif program is False and _text(ref.get("code")):
        out.append("referral.program is false but referral.code is set: say which one is true")

    if data.get("status") in RETIRED_STATUSES and not new:
        pass  # retired after admission: the rest of its record still holds
    elif data.get("status") not in LIVE_STATUSES:
        out.append(
            f"status is {data.get('status')!r}: a new entry is active or beta; a dead or dropped provider is never added"
        )

    if data.get("terms") is None:
        out.append("terms is missing: record terms.url, terms.checked and the VM verdict terms.vm")
    out.extend(terms_findings(data.get("terms")))

    if not is_https_url(data.get("website")):
        out.append("website must be an https:// URL")
    cashout = data.get("cashout")
    if not isinstance(cashout, dict) or cashout.get("method") not in CASHOUT_METHODS:
        out.append(f"cashout.method must be one of {sorted(CASHOUT_METHODS)}: every entry says how the money comes out")
    payout = data.get("payout")
    if not isinstance(payout, dict) or payout.get("model") not in PAYOUT_MODELS:
        out.append(f"payout.model must be one of {sorted(PAYOUT_MODELS)}")
    disclosure = data.get("disclosure")
    if not isinstance(disclosure, dict) or not (
        _text(disclosure.get("sells")) and _text(disclosure.get("third_party_traffic"))
    ):
        out.append("disclosure needs at least sells and third_party_traffic")
    if not isinstance(data.get("platforms"), list) or not data.get("platforms"):
        out.append("platforms must list where the provider runs")
    if data.get("status") in LIVE_STATUSES and not isinstance(data.get("rating"), dict):
        out.append("an active or beta entry needs a rating block (services/_ratings.yml)")

    slug = data.get("slug")
    guide = guides_dir / f"{slug}.md" if isinstance(slug, str) else None
    if guide is not None and not guide.exists():
        out.append(f"no guide: write docs/guides/{slug}.md (python scripts/new_service_stub.py {slug})")
    elif guide is not None and SCAFFOLD_MARK in guide.read_text(encoding="utf-8"):
        out.append(
            f"docs/guides/{slug}.md still has {SCAFFOLD_MARK}: redraw it from the filled entry "
            f"(python scripts/new_service_stub.py {slug} --force)"
        )
    return out


def load_baseline(path: pathlib.Path) -> set[str]:
    if not path.exists():
        return set()
    slugs = set()
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.split("#", 1)[0].strip()
        if line:
            slugs.add(line)
    return slugs


def slugs_at(ref: str, services_dir: pathlib.Path) -> set[str]:
    """The entry slugs (file stems) the catalog had at a git commit."""
    rel = services_dir.resolve().relative_to(ROOT).as_posix()
    listing = subprocess.run(
        ["git", "-C", str(ROOT), "ls-tree", "-r", "--name-only", ref, "--", rel],
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    stems = set()
    for line in listing.splitlines():
        path = pathlib.PurePosixPath(line).relative_to(rel)
        if path.suffix in (".yml", ".yaml") and not any(part.startswith("_") for part in path.parts):
            stems.add(path.stem)
    return stems


def entry_files(services_dir: pathlib.Path) -> list[pathlib.Path]:
    """Every file the app loads as an entry: .yml and .yaml at any depth,
    except names starting with "_" (app.catalog.is_service_file)."""
    files = [*services_dir.rglob("*.yml"), *services_dir.rglob("*.yaml")]
    return sorted(p for p in files if not any(part.startswith("_") for part in p.relative_to(services_dir).parts))


def check(
    services_dir: pathlib.Path, guides_dir: pathlib.Path, baseline: set[str], before: set[str] | None = None
) -> list[str]:
    """before: the slugs the catalog had at the base commit, or None when unknown."""
    findings: list[str] = []
    seen: set[str] = set()
    for path in entry_files(services_dir):
        raw = path.read_text(encoding="utf-8")
        rel = path.relative_to(services_dir).as_posix()
        try:
            data = yaml.safe_load(raw)
        except yaml.YAMLError as exc:
            findings.append(f"{rel}: does not parse: {exc}")
            continue
        if not isinstance(data, dict):
            findings.append(f"{rel}: is not a mapping")
            continue
        slug = data.get("slug") or path.stem
        seen.add(slug)
        if SCAFFOLD_MARK in raw:
            findings.append(f"{rel}: still has {SCAFFOLD_MARK} placeholders; fill them in or delete the lines")
        # Rules for every entry, baseline or not.
        always = [f"terms: {e}" if not e.startswith("terms") else e for e in terms_findings(data.get("terms"))]
        always += extension_findings(data)
        if data.get("status") in LIVE_STATUSES:
            always += image_findings(data, refuse_latest=False)
        new = before is not None and slug not in before and path.stem not in before
        intake = intake_findings(data, guides_dir, new=new)
        if slug in baseline:
            findings += [f"{rel}: {e}" for e in dict.fromkeys(always)]
            if not intake:
                findings.append(
                    f"{rel}: now passes every intake rule; take {slug} off {BASELINE.name} so it stays that way"
                )
        else:
            findings += [f"{rel}: {e}" for e in dict.fromkeys(always + intake)]
    for slug in sorted(baseline - seen):
        findings.append(f"{BASELINE.name}: {slug} has no catalog entry; take it off the baseline")
    return findings


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--services", type=pathlib.Path, default=ROOT / "services")
    parser.add_argument("--guides", type=pathlib.Path, default=ROOT / "docs" / "guides")
    parser.add_argument("--baseline", type=pathlib.Path, default=BASELINE)
    parser.add_argument(
        "--base", help="git commit before the change: a retired entry with no file there is new, and refused"
    )
    args = parser.parse_args(argv)
    baseline = load_baseline(args.baseline)
    before = None
    if args.base:
        try:
            before = slugs_at(args.base, args.services)
        except ValueError:
            parser.error(f"--base needs --services inside this checkout, not {args.services}")
        except subprocess.CalledProcessError as exc:
            parser.error(f"--base {args.base}: git cannot list services/ there: {exc.stderr.strip()}")
    findings = check(args.services, args.guides, baseline, before)
    for finding in findings:
        print(finding)
    total = len(entry_files(args.services))
    if findings:
        print(f"\n{len(findings)} finding(s). The rules are in the docstring of scripts/check_catalog_intake.py.")
        return 1
    print(f"Catalog intake: every entry passes ({len(baseline)} on the baseline, {total} files read).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
