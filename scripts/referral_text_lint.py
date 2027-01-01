"""Lint the catalog against the referral rule.

Where a provider has a referral link (referral.code and referral.signup_url),
every way to reach the provider that CashPilot shows a new user must be that
link: a plain address beside it lets a new user sign up without the code, and
the referral earns nothing. There is no direct link beside the affiliate link.

Every URL is read through one parser, canonical_url(), so an address is judged
by where it goes, not by how it is spelled ("app.grass。io", "/%72egister",
"/x/../register" and "/#/register" are what they look like to a browser). What
it cannot read for certain it refuses: a backslash, "%2F" or "%5C" in the path,
";" path parameters, a "#!" route, and a host that is not an ASCII DNS name
("app.graß.io", "[::1]").

What is checked, for each provider with a referral link: every string value in
its service file, at any depth, and every string of the provider in
services/_i18n/*.yml (en.yml holds the English, keyed <slug>.<field>; each other
file holds a translation). A value that is a URL, or sits in a field named like
one, must be in exactly one class:

  signup    SIGNUP_FIELDS. Must equal the signup URL, compared canonically.
  account   ACCOUNT_LINKS: pages behind the provider's sign-in. The apps show
            them only once the service is in use (web accountLink(), Desktop
            accountLink()), and then never the referral link. Each opens a page
            on the default port of a host the data lists for the provider (the
            signup host, an alias in provider_domains, or one in account_hosts,
            verified or declared), whose path and fragment route are neither a
            signup, invite or landing path, another invite on the signup's own
            route, nor the site's front page, and whose query names no signup,
            register, join, invite or ref. A front page passes only on a verified
            account host whose evidence, loaded signed out, is that front page.
            The signup URL itself is not an account link, and no path or
            route or fragment segment, host label, query or fragment name or
            value is the referral code.
  citation  CITATIONS: the page a fact is taken from. Any page; every app draws
            citations through one helper, never as a primary button.
  excluded  EXCLUDED: shown nowhere as a way to the provider; each says why.

A URL field in no class fails, so a new field is classified before it ships.
Every other string is text a reader sees, checked as described in check_text().

The per-provider data (signup, invite and landing paths; hosts on other domains;
account hosts, verified with their evidence or declared) lives in
services/_referral_rules.yml.

Service files are found the way the web app finds them (app/catalog.py,
_load_from_disk): every *.yml and *.yaml under services/, at any depth, except
files and folders whose name starts with "_".

The same file runs in GeiserX/CashPilot (where the catalog is edited) and in
GeiserX/CashPilot-Desktop (which vendors services/). Keep the two copies equal.

    python scripts/referral_text_lint.py [services_dir]

Exit code 1 lists every violation. There is no allowlist: fix the content.
"""

from __future__ import annotations

import datetime
import json
import pathlib
import re
import sys
import unicodedata
from collections.abc import Iterator
from dataclasses import dataclass
from html.parser import HTMLParser
from urllib.parse import parse_qsl, unquote, unquote_plus, urlsplit

import yaml

#: Characters that can sit inside an address: printable ASCII without
#: whitespace, quotes and brackets. Anything else ends one ("x.io에서", "(x.io)").
URL_CHARS = frozenset(chr(c) for c in range(0x21, 0x7F)) - set("<>\"'()[]{}")
#: Punctuation a sentence may put after an address: "see repocket.com."
SENTENCE_END = ".,;:!?"
#: Dots a browser reads as "." in a host name (full-width, ideographic, halfwidth).
DOTS = str.maketrans({"。": ".", "．": ".", "｡": "."})
#: Characters RFC 3986 says mean the same percent-encoded or not.
UNRESERVED = frozenset("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~")
#: Our own docs site: a guide link is not a way to sign up with the provider.
OWN_SITE = "https://geiserx.github.io/CashPilot/"
DOCS_URL = re.compile(re.escape(OWN_SITE) + r"(?:[A-Za-z0-9_-]+/)*(?:#[A-Za-z0-9_-]+)?", re.IGNORECASE)
#: A node's own local address ("http://127.0.0.1:14449") is not the provider's.
LOCAL_HOST = re.compile(
    r"^(localhost|127(\.\d+){3}|10(\.\d+){3}|192\.168(\.\d+){2}|172\.(1[6-9]|2\d|3[01])(\.\d+){2})$"
)
#: An ASCII DNS name; anything else in a host is refused, not guessed at.
DNS_NAME = re.compile(r"^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$")
#: The date a host or route was checked signed out.
ISO_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
#: A query naming a signup is a signup, whatever its path: "?ref=", "?invite=".
#: A word of a query parameter's name or value that names a signup, invite or
#: referral. Matched on whole words, so "?view=refresh" is not "ref".
SIGNUP_QUERY = re.compile(
    r"\b(?:sign ?up|register|registration|join|invit\w*|ref|refs|refer|referr\w*|referral\w*|referred\w*)\b"
)
#: Second-level labels under which a registrable domain has three labels.
SECOND_LEVELS = {"co", "com", "net", "org", "gov", "edu", "ac"}
RULES_FILE = "_referral_rules.yml"

#: Signup surfaces: a page a new user opens before having an account. The
#: website shows only where the signup URL is empty (the setup form and the
#: service detail in app/static/js/app.js; app/templates/service_detail.html;
#: Desktop frontend/src/render/catalog.ts, details.ts). An account in use
#: never opens it: the deployed row and the reminders read only
#: cashout.dashboard_url (accountLink(), obligations.account_url()). It is
#: checked only when the provider has no dashboard URL (checked_strings()).
SIGNUP_FIELDS = {"referral.signup_url", "website"}

#: Account links: pages behind the provider's sign-in.
ACCOUNT_LINKS = {
    "cashout.dashboard_url",
    "daily_reward.url",
    "device_link.url",
    "support_url",
    "obligations[].url",
}

#: Citations: the page a fact is taken from. Each app renders them through one
#: helper (CITATION_HELPERS); rating text may also cite a page in its words.
CITATIONS = {
    "obligations[].source",
    "daily_reward.source",
    "daily_reward.auto_claim.source",
    "mining.dev_fee_source",
    "rating.pros[].source",
    "rating.cons[].source",
    "browser_extension.terms.source",
    "requirements.proxy_risk.source",
    "requirements.proxy_prohibited.source",
    "requirements.container_prohibited.source",
    "incidents[].source_url",
}
#: Rating lines may cite their source in their text, in the service file
#: ("rating.cons[].text") and in a translation ("rating.cons.2.text").
RATING_TEXT = re.compile(r"^rating\.(pros|cons)(\[\]|\.\d+)\.text$")

#: Paths that are not checked. Each is shown nowhere as a way to the provider.
EXCLUDED = {
    # What the container runs, never a link: app/compose_generator.py:243-256
    # writes them into the compose file. The image is a reference such as
    # "repocket/repocket:1.2"; a command may hold a pool address
    # ("stratum+ssl://xmr.kryptex.network:8029") the miner needs.
    "docker.image": "container config, not a link",
    "docker.command": "container config, not a link",
    "docker.entrypoint[]": "container config, not a link",
    # Installers and binaries the app downloads itself and checks against a
    # SHA-256 or a signature, never shown as links. Desktop-only fields, from its
    # catalog-overlay/: CashPilot-Desktop internal/runtime/native.go:343 fetches
    # native.binaries[].url, internal/macvm/guest.go:154-158 fetches
    # guest.macos.download inside the Secure VM.
    "native.binaries[].url": "a binary the app downloads, not a link",
    "guest.macos.download": "an installer the app downloads, not a link",
    # The vendor's installer page for the Windows Secure VM, used once the user
    # has an account (CashPilot-Desktop internal/catalog/catalog.go:616-622). No
    # renderer shows it: frontend/src/ reads it only in the generated
    # wailsjs/go/models.ts type, and the Go side only validates it
    # (internal/catalog/guest_test.go:54).
    "guest.windows.download_page": "an installer page used after signup, shown by no renderer",
    # Operational config prefilled into a setup input as its value, such as
    # ProxyBase's API endpoint https://api.proxybase.xyz: app/static/js/app.js:3125-3126
    # and Desktop frontend/src/render/wizard.ts:145 put it in <input value="...">.
    "docker.env[].default": "an input's prefilled config value, not a link",
    # Backend-only notes, never shown: not in I18N_FIELDS, whose comment says so
    # (app/catalog.py:1543-1546), and read by nothing in app/static/js/app.js,
    # app/templates/ or Desktop frontend/src/render/.
    "collector.notes": "backend-only, never shown",
    "rating.notes.account_safety": "backend-only, never shown",
    "rating.notes.earnings_realism": "backend-only, never shown",
    "rating.notes.identity_checks": "backend-only, never shown",
    "rating.notes.longevity": "backend-only, never shown",
    "rating.notes.payout_record": "backend-only, never shown",
    "rating.notes.privacy": "backend-only, never shown",
    "rating.notes.payout_terms": "backend-only, never shown",
    "rating.notes.support": "backend-only, never shown",
    "rating.notes.terms_fit": "backend-only, never shown",
    "rating.notes.traffic_transparency": "backend-only, never shown",
    # The intake record of the terms a person read (services/_schema.yml:57-61),
    # read only by scripts/check_catalog_intake.py; nothing in app/ or Desktop
    # frontend/src/render/ shows it.
    "terms.url": "an intake record, never shown",
}

#: How each app renders a citation: one helper, in one file, whose markup
#: holds no primary-button class. check_renderers() also refuses a citation
#: field rendered as a link anywhere else, and a primary class in a translated
#: link.
CITATION_HELPERS = {
    "web": {
        "probe": "app/static/js/app.js",
        "helper": ("app/static/js/app.js", "  function citationLink(", "\n  }\n"),
        "renderers": ["app/static/js/app.js", "app/templates/*.html"],
        "locales": "app/i18n/*.json",
    },
    "desktop": {
        "probe": "frontend/src/render",
        "helper": ("frontend/src/render/citation.ts", "export function citationLink(", "\n}\n"),
        "renderers": ["frontend/src/render/*.ts"],
        "locales": "frontend/src/locales/*.json",
    },
}
#: A primary button or call to action. Desktop styles a plain "primary" class
#: as one (frontend/src/style.css), the web "btn-primary".
PRIMARY_CLASSES = {"primary", "btn-primary", "cta"}
#: A link or button attribute built from a citation field, in JS or Jinja.
CITATION_ATTR = re.compile(
    r"""(?:href|data-[a-z-]*url)\s*=\s*["']?\s*(?:\$\{|\{\{)[^}]*\b(?:source|dev_fee_source|devFeeSource)\b"""
)


# ---------------------------------------------------------------------------
# One URL parser.
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class CanonicalURL:
    """A URL as a browser resolves it. `route` is a single-page app's route in
    the fragment ("#/payout" -> "/payout"), canonical like a path, else None."""

    host: str
    port: int | None
    path: str
    query: str
    route: str | None
    route_query: str
    fragment: str

    def is_front_page(self) -> bool:
        return self.path == "/" and self.route in (None, "/")


@dataclass(frozen=True)
class Invalid:
    reason: str

    def __bool__(self) -> bool:
        return False


def _decode_unreserved(text: str) -> str:
    def one(match: re.Match[str]) -> str:
        char = chr(int(match.group(1), 16))
        return char if char in UNRESERVED else "%" + match.group(1).upper()

    return re.sub(r"%([0-9A-Fa-f]{2})", one, text)


def _canonical_path(path: str) -> str:
    """Unreserved characters decoded, "." and ".." resolved (RFC 3986 5.2.4).
    Empty segments stay: "//ref/CODE" is another path than "/ref/CODE"."""
    rest, out = _decode_unreserved(path), ""
    while rest:
        if rest.startswith(("../", "./")):
            rest = rest[rest.index("/") + 1 :]
        elif rest.startswith("/./") or rest == "/.":
            rest = "/" + rest[3:]
        elif rest.startswith("/../") or rest == "/..":
            rest = "/" + rest[4:]
            out = out[: out.rfind("/")] if "/" in out else ""
        elif rest in (".", ".."):
            rest = ""
        else:
            end = rest.find("/", 1)
            end = len(rest) if end < 0 else end
            out, rest = out + rest[:end], rest[end:]
    return out if out.startswith("/") else "/" + out


def canonical_url(raw: str) -> CanonicalURL | Invalid:
    """The one parser every URL check uses. Only https, no user part, a port
    in range; the host an ASCII DNS name, lowercased, without a trailing dot.
    It fails closed on what browsers read differently from urlsplit."""
    text = str(raw or "").strip().translate(DOTS)
    if "\\" in text:
        return Invalid("has a backslash")
    try:
        parts = urlsplit(text)
    except ValueError as exc:
        return Invalid(f"unparseable ({exc})")
    if re.search(r"%(2f|5c)", parts.path, re.IGNORECASE):
        return Invalid("has an encoded slash in its path")
    if ";" in parts.path:
        return Invalid("has path parameters (;)")
    if parts.fragment.startswith("!"):
        return Invalid("has a #! route")
    if parts.scheme.lower() != "https":
        return Invalid("not an https URL")
    if "@" in parts.netloc:
        return Invalid("has a user part")
    try:
        port = parts.port
    except ValueError:
        return Invalid("has an invalid port")
    host = unquote(parts.hostname or "").translate(DOTS).rstrip(".").lower()
    if not host:
        return Invalid("has no host")
    if not DNS_NAME.match(host):
        return Invalid("has a host that is not an ASCII DNS name")
    route, route_query = None, ""
    if parts.fragment.startswith("/"):
        route_path, _, route_query = parts.fragment.partition("?")
        # A fragment route is a path the app reads: the same ambiguity checks.
        if re.search(r"%(2f|5c)", route_path, re.IGNORECASE):
            return Invalid("has an encoded slash in its fragment route")
        if ";" in route_path:
            return Invalid("has path parameters (;) in its fragment route")
        route = _canonical_path(route_path)
    return CanonicalURL(
        host=host,
        port=None if port == 443 else port,
        path=_canonical_path(parts.path),
        query=parts.query,
        route=route,
        route_query=route_query,
        fragment=parts.fragment,
    )


def domain(host: str) -> str:
    """The registrable domain of a host: "app.repocket.com" -> "repocket.com"."""
    labels = host.lower().rstrip(".").split(".")
    if len(labels) >= 3 and labels[-2] in SECOND_LEVELS and len(labels[-1]) == 2:
        return ".".join(labels[-3:])
    return ".".join(labels[-2:])


# ---------------------------------------------------------------------------
# The per-provider data.
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class Provider:
    slug: str
    name: str
    signup: str
    canonical_signup: CanonicalURL | Invalid
    domains: frozenset[str]
    signup_paths: tuple[str, ...]
    #: Hosts whose front page an account link may open: verified account hosts
    #: whose evidence is that front page, loaded signed out.
    front_page_hosts: frozenset[str]
    #: Every host an account link may open: the signup host, the aliases and
    #: the account hosts, verified or declared.
    account_hosts: frozenset[str] = frozenset()
    #: (host, path, route) a fragment route may open: spa_routes in the rules,
    #: on the HTTP path of its evidence URL.
    spa_routes: frozenset[tuple[str, str, str]] = frozenset()
    #: The signup's own route with its code as a wildcard ("/ref/[^/]+"), on the
    #: signup host: any other code there is another referrer's invite.
    invite_route: re.Pattern[str] | None = None
    #: referral.code: an account link never carries it.
    code: str = ""


class _UniqueKeyLoader(yaml.SafeLoader):
    """yaml.safe_load that refuses a key written twice in one mapping. The plain
    loader keeps the last copy, so a second signup_paths would drop the first's
    paths without a word. Aliases and << merges still load as usual.

    The check runs in flatten_mapping, on each mapping node the first time it is
    reached, before PyYAML merges into it: flattening rewrites node.value in
    place with the inherited keys, so a merged node checked afterwards would show
    an inherited key and its valid override as a key written twice."""

    def flatten_mapping(self, node: yaml.MappingNode) -> None:
        checked = self.__dict__.setdefault("_checked_nodes", set())
        if id(node) not in checked:
            checked.add(id(node))
            seen: set[object] = set()
            for key_node, _ in node.value:
                if key_node.tag == "tag:yaml.org,2002:merge":
                    continue
                key = self.construct_object(key_node, deep=True)
                if key in seen:
                    line = key_node.start_mark.line + 1
                    raise ValueError(f"{RULES_FILE}:{line}: the key {key!r} is written twice in one mapping")
                seen.add(key)
        super().flatten_mapping(node)


def load_rules(services_dir: pathlib.Path) -> dict:
    """services/_referral_rules.yml; the lint fails closed without it."""
    text = (services_dir / RULES_FILE).read_text(encoding="utf-8")
    data = yaml.load(text, Loader=_UniqueKeyLoader) or {}  # noqa: S506 - a SafeLoader subclass
    if not (data.get("signup_paths") or {}).get("default"):
        raise ValueError(f"{RULES_FILE} has no signup_paths.default")
    if "account_only_hosts" in data:
        raise ValueError(f"{RULES_FILE}: account_only_hosts is gone; list the host in account_hosts as verified")
    for slug, entries in (data.get("account_hosts") or {}).items():
        for entry in entries or []:
            where = f"{RULES_FILE}: account_hosts.{slug}"
            if not isinstance(entry, dict):
                raise ValueError(f"{where} lists {entry!r}; each entry is a mapping with host and status")
            host = str(entry.get("host") or "")
            if not DNS_NAME.match(host):
                raise ValueError(f"{where} lists {host!r}, not a host name")
            status = entry.get("status")
            if status == "declared":
                continue
            if status != "verified":
                raise ValueError(f"{where} {host}: status is {status!r}, not verified or declared")
            evidence = entry.get("evidence") or {}
            missing = [key for key in ("url", "shows") if not str(evidence.get(key) or "").strip()]
            if not _iso_date(entry.get("date")):
                missing.insert(0, "date (YYYY-MM-DD)")
            if missing:
                raise ValueError(f"{where} {host} is verified without {missing}")
            seen = canonical_url(str(evidence["url"]))
            if not seen or seen.host != host.lower():
                raise ValueError(f"{where} {host}: the evidence URL {evidence['url']!r} is not on that host")
    _spa_routes(data)
    return data


def _iso_date(value: object) -> bool:
    """A calendar date written YYYY-MM-DD (YAML reads it as a date). A timestamp
    is a datetime, which is also a date; it is not a date alone."""
    if isinstance(value, datetime.datetime):
        return False
    if isinstance(value, datetime.date):
        return True
    try:
        return bool(ISO_DATE.match(str(value))) and bool(datetime.date.fromisoformat(str(value)))
    except ValueError:
        return False


def _spa_routes(data: dict) -> None:
    """spa_routes: each documented route on a listed host, with signed-out evidence."""
    for slug, entries in (data.get("spa_routes") or {}).items():
        for entry in entries or []:
            where = f"{RULES_FILE}: spa_routes.{slug}"
            if not isinstance(entry, dict):
                raise ValueError(f"{where} lists {entry!r}; each entry is a mapping")
            host, route = str(entry.get("host") or ""), str(entry.get("route") or "")
            evidence = entry.get("evidence") or {}
            missing = [key for key in ("url", "shows") if not str(evidence.get(key) or "").strip()]
            if not _iso_date(entry.get("date")):
                missing.insert(0, "date (YYYY-MM-DD)")
            if not DNS_NAME.match(host) or not route.startswith("/") or route == "/" or missing:
                raise ValueError(f"{where} needs a host, a route other than / and evidence {missing}")
            seen = canonical_url(str(evidence["url"]))
            # provider_of keys a route on (host, path, route), not the port, so
            # evidence on another port would vouch for the default one.
            if not seen or seen.host != host.lower() or seen.port is not None or seen.route != _canonical_path(route):
                raise ValueError(
                    f"{where}: the evidence URL {evidence['url']!r} is not that route on {host}, default port"
                )


def _account_entries(rules: dict, slug: str) -> list[dict]:
    return list((rules.get("account_hosts") or {}).get(slug) or [])


def _front_page_verified(entry: dict) -> bool:
    """A verified host whose evidence, loaded signed out, is its own front page."""
    if entry.get("status") != "verified":
        return False
    seen = canonical_url(str((entry.get("evidence") or {}).get("url") or ""))
    # The plain root a link opens: default port, no query, no fragment.
    return (
        bool(seen)
        and seen.host == str(entry["host"]).lower()
        and seen.port is None
        and seen.path == "/"
        and not seen.query
        and not seen.fragment
    )


def provider_of(service: dict, rules: dict) -> Provider | None:
    """The referral facts of a provider with a referral link, else None."""
    ref = service.get("referral") or {}
    signup, code = str(ref.get("signup_url") or "").strip(), str(ref.get("code") or "").strip()
    if not (signup and code):
        return None
    slug = str(service.get("slug") or "")
    own = canonical_url(signup)
    aliases = {str(alias).lower() for alias in (rules.get("provider_domains") or {}).get(slug) or []}
    entries = _account_entries(rules, slug)
    front_pages = {str(entry["host"]).lower() for entry in entries if _front_page_verified(entry)}
    listed = {str(entry["host"]).lower() for entry in entries}
    account_hosts = aliases | listed | ({own.host} if own else set())
    # The dashboard's own host is not taken from the dashboard: that would let
    # any address declare itself the provider's.
    website = canonical_url(str(service.get("website") or ""))
    hosts = account_hosts | ({website.host} if website else set())
    domains = {domain(host) for host in hosts if "." in host}
    paths = (rules.get("signup_paths") or {}).get("providers", {}).get(slug) or {}
    drop = {str(entry).lower() for entry in paths.get("drop") or []}
    signup_paths = [entry for entry in rules["signup_paths"]["default"] if str(entry).lower() not in drop]
    signup_paths += list(paths.get("add") or [])
    if own and own.path != "/":
        signup_paths.append(own.path)
    invite_route = None
    if own and code in own.path:
        invite_route = re.compile(
            "^" + "[^/]+".join(re.escape(part) for part in own.path.split(code)) + "/?$", re.IGNORECASE
        )
    return Provider(
        slug=slug,
        name=str(service.get("name") or ""),
        signup=signup,
        canonical_signup=own,
        domains=frozenset(domains),
        signup_paths=tuple(str(entry) for entry in signup_paths),
        front_page_hosts=frozenset(front_pages),
        spa_routes=frozenset(
            (seen.host, seen.path, seen.route)
            for entry in (rules.get("spa_routes") or {}).get(slug) or []
            if (seen := canonical_url(str((entry.get("evidence") or {}).get("url") or ""))) and seen.route
        ),
        account_hosts=frozenset(account_hosts),
        invite_route=invite_route,
        code=code,
    )


# ---------------------------------------------------------------------------
# URL fields.
# ---------------------------------------------------------------------------
def _under(path: str, entry: str) -> bool:
    path, entry = path.lower(), entry.lower()
    if entry.endswith("*"):
        return path.startswith(entry[:-1])
    return path == entry or path.startswith(entry.rstrip("/") + "/")


def check_signup_field(where: str, url: str, provider: Provider) -> list[str]:
    """A signup surface opens the signup URL, compared canonically."""
    if canonical_url(url) == provider.canonical_signup and provider.canonical_signup:
        return []
    return [f"{where}: {url!r} is not the referral link {provider.signup!r}"]


def _names_signup(text: str) -> bool:
    """Whether a query name or value has a signup word: "ref", "sca_ref",
    "referralCode", "sign-up"; not "refresh" or "joined"."""
    words = re.sub(r"([a-z0-9])([A-Z])", r"\1 \2", text).lower()
    return bool(SIGNUP_QUERY.search(" ".join(re.findall(r"[a-z0-9]+", words))))


def _fragment_pairs(link: CanonicalURL) -> list[tuple[str, str]]:
    """The name=value pairs of a fragment that is not a "#/" route: "#ref=X",
    "#invite?code=X". A "#/" route's query is link.route_query."""
    if link.route is not None or not link.fragment:
        return []
    head, _, query = _decode_unreserved(link.fragment).partition("?")
    pairs = parse_qsl(query, keep_blank_values=True)
    if "=" in head:
        pairs += parse_qsl(head, keep_blank_values=True)
    return pairs


def _carries_code(link: CanonicalURL, code: str) -> bool:
    """Whether any whole segment of the link is the code: a host label, a
    path, route or fragment segment, or a query or fragment name or value.
    Every part is fully percent-decoded, then cut at each character that is
    not a letter, digit, "_" or "-", so no delimiter ("#", "?", "&", "=",
    "/", ".") can hide the code inside a longer segment."""
    whole = re.compile(rf"(?<![A-Za-z0-9_-]){re.escape(code)}(?![A-Za-z0-9_-])", re.IGNORECASE)
    fields = (link.host, link.path, link.query, link.route or "", link.route_query, link.fragment)
    return any(whole.search(unquote_plus(field)) for field in fields)


def check_account_link(where: str, url: str, provider: Provider) -> list[str]:
    """An account link opens a page behind the sign-in, on a host listed for the provider."""
    link = canonical_url(url)
    if not link:
        return [f"{where}: {url!r} {link.reason}"]
    if link == provider.canonical_signup:
        return [f"{where}: {url!r} is the referral link; an account in use is never sent back to it"]
    if provider.code and _carries_code(link, provider.code):
        return [f"{where}: {url!r} carries the referral code {provider.code!r}; an account in use never gets it"]
    if link.host not in provider.account_hosts:
        return [
            f"{where}: {url!r} opens {link.host}, which {RULES_FILE} does not list for {provider.slug} "
            "(the signup host, provider_domains or account_hosts)"
        ]
    if link.port is not None:
        return [f"{where}: {url!r} opens port {link.port}, not the default one"]
    for name, pairs in (
        ("query", parse_qsl(link.query, keep_blank_values=True)),
        ("route query", parse_qsl(link.route_query, keep_blank_values=True)),
        ("fragment", _fragment_pairs(link)),
    ):
        if any(_names_signup(part) for pair in pairs for part in pair):
            return [f"{where}: {url!r} has a {name} that names a signup, invite or referral"]
    signup_host = provider.canonical_signup.host if provider.canonical_signup else None
    if provider.invite_route and link.host == signup_host and provider.invite_route.match(link.path):
        return [f"{where}: {url!r} is an invite link on the signup's own route"]
    for name, path in (("path", link.path), ("route", link.route)):
        if path is None:
            continue
        for entry in provider.signup_paths:
            if _under(path, entry):
                return [f"{where}: {url!r} opens a signup, invite or landing page ({name} {entry})"]
    # "#/" on the front page is the front page (checked below); anywhere else a
    # fragment route is a page the app draws, and needs its own evidence.
    front_route = link.route == "/" and link.path == "/"
    if link.route is not None and not front_route and (link.host, link.path, link.route) not in provider.spa_routes:
        return [
            f"{where}: {url!r} opens the fragment route {link.route!r}, which {RULES_FILE} does not "
            f"document for {provider.slug} (spa_routes)"
        ]
    if link.is_front_page() and link.host not in provider.front_page_hosts:
        return [
            f"{where}: {url!r} opens the front page of {link.host}, which {RULES_FILE} does not list as verified "
            "with that front page as its evidence"
        ]
    return []


def _is_citation_name(path: str) -> bool:
    return path.rsplit(".", 1)[-1] in ("source", "dev_fee_source")


def _is_url_shaped(path: str, text: str) -> bool:
    last = path.rsplit(".", 1)[-1].removesuffix("[]")
    named = last in ("url", "website") or last.endswith(("_url", "_page")) or last in ("download", "source")
    return named or bool(re.fullmatch(r"[A-Za-z][A-Za-z0-9+.-]*://\S*", text.strip()))


def classify(path: str, text: str) -> str | None:
    """signup, account, citation, excluded, text; None for an unclassified URL field."""
    if path in EXCLUDED:
        return "excluded"
    if path in SIGNUP_FIELDS:
        return "signup"
    if path in ACCOUNT_LINKS:
        return "account"
    if path in CITATIONS or RATING_TEXT.match(path):
        return "citation"
    if _is_url_shaped(path, text) or _is_citation_name(path):
        return None
    return "text"


# ---------------------------------------------------------------------------
# Text a reader sees.
# ---------------------------------------------------------------------------
class _Parsed(HTMLParser):
    """A string as a reader sees it: its hrefs, other attribute values and text."""

    def __init__(self, text: str) -> None:
        super().__init__(convert_charrefs=True)
        self.hrefs: list[str] = []
        self.attributes: list[str] = []
        self.parts: list[str] = []
        self.feed(text)
        self.close()

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        for name, value in attrs:
            (self.hrefs if name == "href" else self.attributes).append(value or "")

    def handle_data(self, data: str) -> None:
        self.parts.append(data)

    @property
    def text(self) -> str:
        return "".join(self.parts)


def _ends(text: str, end: int) -> bool:
    """Whether an address ending at `end` ends there, sentence punctuation aside."""
    while end < len(text) and text[end] in SENTENCE_END:
        end += 1
    return end == len(text) or text[end] not in URL_CHARS


def _remove_whole(text: str, address: str) -> str:
    """Blank every occurrence of `address` that is a whole address, not part of one."""
    if not address:
        return text
    start = 0
    while (at := text.find(address, start)) >= 0:
        end = at + len(address)
        if (at == 0 or text[at - 1] not in URL_CHARS) and _ends(text, end):
            text = text[:at] + " " * len(address) + text[end:]
        start = end
    return text


def _remove_docs(text: str) -> str:
    for match in DOCS_URL.finditer(text):
        at, end = match.span()
        if (at == 0 or text[at - 1] not in URL_CHARS) and _ends(text, end):
            text = text[:at] + " " * (end - at) + text[end:]
    return text


def _span_at(text: str, at: int) -> tuple[int, int]:
    """The address-like run of characters around position `at`."""
    start, end = at, at
    while start > 0 and text[start - 1] in URL_CHARS:
        start -= 1
    while end < len(text) and text[end] in URL_CHARS:
        end += 1
    return start, end


def _leftovers(text: str, domains: frozenset[str]) -> list[str]:
    """What still reaches the provider, or any site, once the allowed addresses are gone.

    Each address is reported once, however many rules it breaks.
    """
    low = text.lower()
    hits = [match.start() for root in sorted(domains) for match in re.finditer(re.escape(root), low)]
    hits += [match.start() for match in re.finditer(r"www\.", low)]
    for match in re.finditer(r"//", low):
        authority = ""
        for char in text[match.end() :]:
            if char not in URL_CHARS or char in "/?#":
                break
            authority += char
        authority = authority.rstrip(SENTENCE_END)
        scheme = match.start() > 0 and low[match.start() - 1] == ":"
        if not scheme and not re.match(r"[a-z0-9]", authority, re.IGNORECASE):
            continue
        # The host comes after any user part ("user@host"), before any port.
        host = authority.rpartition("@")[2]
        host = host.rsplit(":", 1)[0] if re.search(r":\d*$", host) else host
        if "@" not in authority and LOCAL_HOST.match(host.lower()):
            continue
        hits.append(match.start())
    spans = sorted({_span_at(text, at) for at in hits})
    return [f"names the address {text[start:end]!r}" for start, end in spans]


def _folded(text: str) -> str:
    """Text as its letters read: full-width forms and compatibility characters
    mapped (NFKC), and case folded, so "ß" reads as "ss"."""
    return unicodedata.normalize("NFKC", text).casefold()


def check_text(where: str, text: str, provider: Provider) -> list[str]:
    """The violations in one string a reader sees.

    1. It is parsed as HTML (html.parser). It holds no link at all: catalog text
       shows whatever the service's state, and the referral signup is drawn only
       by each app's signup section, which hides it once the service is in use.
       The visible text is the text a reader sees: tags removed, nothing added
       in their place, entities decoded.
    2. The text is NFKC-normalised and casefolded, dots a browser reads as "."
       become "." and percent-encoded unreserved characters are decoded, so
       "app.grass。io", "app.ｇrass.io", "app.graß.io" and "app.%67rass.io" all
       read as "app.grass.io".
    3. These are removed, each only as a whole address: our own docs URLs and
       the provider's name standing alone ("Earn.fm" pays, not
       "Earn.fm/payouts").
    4. What is left must not contain, in any case, the provider's domains (its
       website, signup and dashboard hosts and the hosts the data lists, so the
       signup URL too, written out or not),
       "www.", "://", or "//" followed by a host. A local address
       ("http://127.0.0.1:4449") is allowed when its host is local and it has
       no user part.
    """
    parsed = _Parsed(text)
    found = [
        f"{where}: a link to {href!r} in text shown in every state; the signup section draws the referral link"
        for href in parsed.hrefs
    ]
    name = _folded(provider.name)
    for shown in [parsed.text, *parsed.attributes]:
        # The name goes first too: a sentence may end in "。" right before it
        # ("…。Earn.fm は…"), which reads as "." once the dots are normalised.
        shown = _remove_whole(shown, provider.name)
        # Docs addresses go before the folding too: it can join an address to
        # the character before it ("：https://" in Chinese becomes "://").
        shown = _remove_docs(shown)
        shown = _decode_unreserved(_folded(shown).translate(DOTS))
        shown = _remove_docs(shown)
        shown = _remove_whole(shown, name)
        found += [
            f"{where}: {problem}, in text shown in every state" for problem in _leftovers(shown, provider.domains)
        ]
    return found


# ---------------------------------------------------------------------------
# The catalog.
# ---------------------------------------------------------------------------
def strings(value: object, path: str = "") -> Iterator[tuple[str, str]]:
    """(path, text) for every string in a service file, lists written as "[]"."""
    if isinstance(value, dict):
        for key, item in value.items():
            yield from strings(item, f"{path}.{key}" if path else str(key))
    elif isinstance(value, list):
        for item in value:
            yield from strings(item, f"{path}[]")
    elif isinstance(value, str):
        yield path, value


def checked_strings(service: dict) -> Iterator[tuple[str, str]]:
    """The strings of a service file; the website only where it is shown."""
    has_dashboard = bool(str((service.get("cashout") or {}).get("dashboard_url") or "").strip())
    for path, text in strings(service):
        if path == "website" and has_dashboard:
            continue
        yield path, text


def check_service(where: str, service: dict, rules: dict) -> list[str]:
    """The violations in one service file; none for a provider without a referral link."""
    provider = provider_of(service, rules)
    if provider is None:
        return []
    found: list[str] = []
    for field, text in checked_strings(service):
        here = f"{where} {field}"
        kind = classify(field, text)
        if kind is None:
            found.append(f"{here}: a URL field the lint does not classify; add it to one class")
        elif kind == "signup":
            found += check_signup_field(here, text, provider)
        elif kind == "account":
            found += check_account_link(here, text, provider)
        elif kind == "text":
            found += check_text(here, text, provider)
    return found


def service_files(services_dir: pathlib.Path) -> Iterator[pathlib.Path]:
    for pattern in ("*.yml", "*.yaml"):
        for path in sorted(services_dir.rglob(pattern)):
            if not any(part.startswith("_") for part in path.relative_to(services_dir).parts):
                yield path


def load_services(services_dir: pathlib.Path) -> list[tuple[str, pathlib.Path, dict]]:
    """Every service file with a slug, in file order; a slug may repeat."""
    services = []
    for path in service_files(services_dir):
        data = yaml.safe_load(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and data.get("slug"):
            services.append((str(data["slug"]), path, data))
    return services


def shown_strings(services_dir: pathlib.Path) -> Iterator[tuple[str, str, str]]:
    """(file, key, text) for every catalog string in every language."""
    for path in sorted((services_dir / "_i18n").glob("*.yml")):
        data = yaml.safe_load(path.read_text(encoding="utf-8")) or {}
        for key, value in data.items():
            text = value.get("text") if isinstance(value, dict) else value
            if isinstance(text, str):
                yield path.name, str(key), text


def lint(services_dir: pathlib.Path) -> tuple[list[str], int]:
    """Every violation in the catalog, and how many strings were checked."""
    rules = load_rules(services_dir)
    providers: dict[str, Provider] = {}
    found: list[str] = []
    checked = 0
    first: dict[str, pathlib.Path] = {}
    for slug, path, service in load_services(services_dir):
        rel = path.relative_to(services_dir).as_posix()
        if slug in first:
            found.append(f"{rel}: the slug {slug!r} is also {first[slug]}'s; every service needs its own")
        first.setdefault(slug, rel)
        if (provider := provider_of(service, rules)) is None:
            continue
        providers.setdefault(slug, provider)
        checked += sum(1 for _ in checked_strings(service))
        found += check_service(rel, service, rules)
    for file, key, text in shown_strings(services_dir):
        slug, _, field = key.partition(".")
        if slug in providers and not RATING_TEXT.match(field):
            checked += 1
            found += check_text(f"_i18n/{file} {key}", text, providers[slug])
    return found, checked


# ---------------------------------------------------------------------------
# How the apps draw citations.
# ---------------------------------------------------------------------------
def _app_at(root: pathlib.Path) -> str | None:
    for app, spec in CITATION_HELPERS.items():
        if (root / spec["probe"]).exists():
            return app
    return None


def _literal_classes(source: str) -> set[str]:
    """Every class-like word inside the string literals of some source code."""
    words: set[str] = set()
    for literal in re.findall(r"'([^'\n]*)'|\"([^\"\n]*)\"|`([^`]*)`", source):
        for text in literal:
            words |= set(re.findall(r"[A-Za-z0-9_-]+", text))
    return words


def check_renderers(root: pathlib.Path) -> list[str]:
    """The app at `root` draws every citation through its helper, never as a
    primary button. A root that is neither app fails: the check never passes
    by finding nothing."""
    app = _app_at(root)
    if app is None:
        return [f"{root}: neither the web app nor Desktop is here; run the lint on a repository's services/"]
    spec = CITATION_HELPERS[app]
    file, start_marker, end_marker = spec["helper"]
    helper_path = root / file
    if not helper_path.is_file():
        return [f"{file}: the citation helper's file is missing"]
    source = helper_path.read_text(encoding="utf-8")
    start = source.find(start_marker)
    end = source.find(end_marker, start) if start >= 0 else -1
    if start < 0 or end < 0:
        return [
            f"{file}: no {start_marker.strip()!r} ... {end_marker.strip()!r}; every citation must render through it"
        ]
    helper = source[start : end + len(end_marker)]
    found = [
        f"{file}: citationLink() can draw the primary class {word!r}"
        for word in sorted(_literal_classes(helper) & PRIMARY_CLASSES)
    ]
    renderers = [path for pattern in spec["renderers"] for path in sorted(root.glob(pattern))]
    if not renderers:
        found.append(f"{root}: no renderer files under {spec['renderers']}")
    for path in renderers:
        text = path.read_text(encoding="utf-8")
        if path == helper_path:
            # Blank the helper but keep its lines, so later line numbers hold.
            text = text.replace(helper, "\n" * helper.count("\n"))
        rel = path.relative_to(root).as_posix()
        # The whole text: an attribute may open on one line and end on the next.
        for match in CITATION_ATTR.finditer(text):
            number = text.count("\n", 0, match.start()) + 1
            snippet = " ".join(match.group(0).split())
            found.append(f"{rel}:{number}: renders a citation without citationLink(): {snippet!r}")
    locales = sorted(root.glob(spec["locales"]))
    if not locales:
        found.append(f"{root}: no translation files under {spec['locales']}")
    for path in locales:
        for key, value in _flat(json.loads(path.read_text(encoding="utf-8"))):
            for classes, href in _links(value):
                where = f"{path.relative_to(root).as_posix()} {key}"
                if classes & PRIMARY_CLASSES:
                    found.append(f"{where}: a translated link is a primary button")
                # A link whose whole address is a placeholder ("{url}") draws a
                # caller's URL outside the helper: pass citationLink()'s markup in.
                if re.fullmatch(r"\{\{?\s*\w+\s*\}?\}", href.strip()):
                    found.append(f"{where}: a translated link to {href!r}; render it with citationLink()")
    return found


def _flat(value: object, key: str = "") -> Iterator[tuple[str, str]]:
    if isinstance(value, dict):
        for name, item in value.items():
            yield from _flat(item, f"{key}.{name}" if key else str(name))
    elif isinstance(value, str):
        yield key, value


def _links(text: str) -> list[tuple[set[str], str]]:
    """The classes and address of every link or button in a translated string."""
    if "<" not in text:
        return []

    class Tags(HTMLParser):
        def __init__(self) -> None:
            super().__init__(convert_charrefs=True)
            self.found: list[tuple[set[str], str]] = []

        def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
            names = dict(attrs)
            if tag in ("a", "button") or "href" in names or "data-url" in names:
                href = names.get("href") or names.get("data-url") or ""
                self.found.append((set((names.get("class") or "").split()), href))

    parser = Tags()
    parser.feed(text)
    parser.close()
    return parser.found


def main(argv: list[str]) -> int:
    root = pathlib.Path(__file__).resolve().parents[1]
    services_dir = pathlib.Path(argv[0]) if argv else root / "services"
    try:
        found, checked = lint(services_dir)
    except OSError as exc:
        print(f"referral text lint: cannot read {exc.filename or services_dir}: {exc.strerror or exc}")
        return 1
    except ValueError as exc:
        print(f"referral text lint: cannot load {services_dir}: {exc}")
        return 1
    found += check_renderers(services_dir.resolve().parent)
    for line in found:
        print(line)
    print(f"referral text lint: {checked} strings of referral providers checked, {len(found)} violations")
    if checked == 0:
        print("referral text lint: read no strings; the catalog path is wrong")
        return 1
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
