"""Read a pasted list of proxies, one per line (docs/proxies.md, "Add many at once").

Proxy sellers and the scripts people move from (InternetIncome's proxies.txt,
money4band, income-generator) write the same proxy in several shapes. This
module turns each line into a proxy definition for ``proxies.clean_definition``
and never into anything else: no line is run, fetched or resolved here.

Shapes read, with ``scheme`` one of socks5, socks5h, http (``socks``/``socks5h``
are SOCKS5; the name is always resolved by the proxy):

    scheme://user:pass@host:port      scheme://host:port
    user:pass@host:port               host:port
    host:port:user:pass               user:pass:host:port
    host,port,user,pass               host port user pass   (tab or spaces)

A line with no scheme takes the kind the owner picked for the paste. In the
four-field shapes a host must be an IPv4 address or a dotted name, and a line
that still fits two shapes (``user.name:1234:gate.example.net:8080``) is refused
as ambiguous rather than guessed.

What comes back never holds a secret: a line's result names its line number,
kind, host and port, and only whether a user and a password are there. An error
never quotes the line, since the line may hold a password.
"""

from __future__ import annotations

import ipaddress
import re
from dataclasses import dataclass
from typing import Any
from urllib.parse import unquote

from app.i18n import t

#: The most lines one paste may hold. A seller's list is rarely longer, and
#: each line becomes an encrypted row.
MAX_LINES = 500
#: The most characters a paste may hold (about 200 per line at MAX_LINES).
MAX_CHARS = 100_000

_SCHEMES = {
    "socks5": "socks5",
    "socks5h": "socks5",
    "socks": "socks5",
    "http": "http",
}
#: Schemes we know and refuse with a reason, rather than calling them unknown.
_REFUSED_SCHEMES = {
    "https": "err.proxy_import.https_proxy",
    "socks4": "err.proxy_import.socks4",
    "socks4a": "err.proxy_import.socks4",
}
_HOST_RE = re.compile(r"^[A-Za-z0-9.-]{1,253}$")
_PORT_RE = re.compile(r"^[0-9]{1,5}$")
_URL_RE = re.compile(r"^(?P<scheme>[A-Za-z][A-Za-z0-9+.-]*)://(?P<rest>.*)$")


@dataclass
class Line:
    """One pasted line, read. ``definition`` holds the secrets; ``view()`` does not."""

    number: int
    kind: str = ""
    host: str = ""
    port: int = 0
    username: str = ""
    password: str = ""
    error: str = ""
    duplicate_of_line: int | None = None
    duplicate_of_proxy: int | None = None

    @property
    def ok(self) -> bool:
        return not self.error and self.duplicate_of_line is None and self.duplicate_of_proxy is None

    def key(self) -> tuple[str, int, str, str]:
        """What makes two lines the same exit. socks5 and http on one host and
        port are the same server. A seller puts a sticky session or a country
        in the user name or in the password, so another user or password on
        that server is another exit; both count."""
        return (self.host.lower(), self.port, self.username, self.password)

    def view(self) -> dict[str, Any]:
        return {
            "line": self.number,
            "ok": self.ok,
            "kind": self.kind,
            "host": self.host,
            "port": self.port,
            "has_user": bool(self.username),
            "has_password": bool(self.password),
            "error": self.error,
            "duplicate_of_line": self.duplicate_of_line,
            "duplicate_of_proxy": self.duplicate_of_proxy,
        }


def _is_port(value: str) -> bool:
    return bool(_PORT_RE.match(value)) and 1 <= int(value) <= 65535


def _host_error(host: str) -> str:
    """Why a host cannot be a proxy's host, or ""."""
    if host.startswith("[") or host.count(":") >= 2:
        return t("err.proxy_import.ipv6_host")
    if not _HOST_RE.match(host):
        return t("err.proxy_import.bad_host")
    try:
        ipaddress.IPv4Address(host)
    except ValueError:
        # A name: a dotted run of digits that is no address is a typo.
        if re.fullmatch(r"[0-9.]+", host):
            return t("err.proxy_import.bad_host")
    return ""


def _split_host_port(text: str) -> tuple[str, str] | None:
    host, sep, port = text.rpartition(":")
    if not sep:
        return None
    return host, port


def _parse_url(number: int, scheme: str, rest: str) -> Line:
    line = Line(number)
    scheme = scheme.lower()
    if scheme in _REFUSED_SCHEMES:
        line.error = t(_REFUSED_SCHEMES[scheme])  # i18n-keys: err.proxy_import.https_proxy, err.proxy_import.socks4
        return line
    if scheme not in _SCHEMES:
        line.error = t("err.proxy_import.unknown_scheme")
        return line
    line.kind = _SCHEMES[scheme]
    rest = rest.rstrip("/")
    if any(c in rest for c in "/?#"):
        line.error = t("err.proxy_import.path_in_url")
        return line
    auth, at, hostport = rest.rpartition("@")
    if at:
        user, colon, password = auth.partition(":")
        # In a URL the user and password are percent-encoded.
        line.username, line.password = unquote(user), unquote(password) if colon else ""
    parts = _split_host_port(hostport)
    if parts is None or not _is_port(parts[1]):
        line.error = t("err.proxy_import.no_port")
        return line
    line.host, line.port = parts[0], int(parts[1])
    return line


def _is_ipv4(host: str) -> bool:
    try:
        ipaddress.IPv4Address(host)
        return True
    except ValueError:
        return False


def _strong_host(host: str) -> bool:
    """A host a seller's list would hold: an IPv4 address or a dotted name.

    In the four-field shapes a bare word ("alice") is far more likely a user
    name than a host, so it never counts as one there."""
    if _host_error(host):
        return False
    try:
        ipaddress.IPv4Address(host)
        return True
    except ValueError:
        return "." in host


def _delimited(number: int, text: str, default_kind: str) -> Line | None:
    """A comma, tab or space separated line, or None when the line is not one.

    Only a split that gives host, port[, user, password] counts, so a comma or
    a space inside a password of a colon line does not make it one. The line
    splits at its first three separators only, so the password keeps any
    after them ("host,port,user,pa,ss" has the password "pa,ss")."""
    for sep in (",", "\t", None):
        if sep is not None and sep not in text:
            continue
        if sep is None and " " not in text:
            continue
        fields = [f.strip() for f in text.split(sep, 3)] if sep else text.split(None, 3)
        if len(fields) in (2, 4) and _is_port(fields[1]) and not _host_error(fields[0]):
            if len(fields) == 4 and not _strong_host(fields[0]):
                continue
            line = Line(number, kind=default_kind, host=fields[0], port=int(fields[1]))
            if len(fields) == 4:
                line.username, line.password = fields[2], fields[3]
            return line
    return None


def _parse_plain(number: int, text: str, default_kind: str) -> Line:
    line = Line(number, kind=default_kind)
    if text.startswith("["):
        line.error = t("err.proxy_import.ipv6_host")
        return line
    if (found := _delimited(number, text, default_kind)) is not None:
        return found
    parts = text.split(":")
    if len(parts) == 2:
        if not _is_port(parts[1]):
            line.error = t("err.proxy_import.no_port")
            return line
        line.host, line.port = parts[0], int(parts[1])
        return line
    # Every reading the line allows, as (host, port, user, password). A
    # password may hold ":" and "@", so a line can fit more than one shape;
    # one that still fits two after the checks below is refused, never guessed,
    # since a wrong guess would show a user name in the host column and send
    # the password to a server it was not meant for.
    readings: dict[str, tuple[str, int, str, str]] = {}
    # host:port:user:pass, the password last and free to hold ":".
    if len(parts) >= 4 and _is_port(parts[1]) and _strong_host(parts[0]):
        readings["hpup"] = (parts[0], int(parts[1]), parts[2], ":".join(parts[3:]))
    # user:pass:host:port, exactly four fields.
    if len(parts) == 4 and _is_port(parts[3]) and _strong_host(parts[2]):
        readings["uphp"] = (parts[2], int(parts[3]), parts[0], parts[1])
    # user:pass@host:port: the host after the last "@", the user before the first ":".
    if "@" in text:
        auth, _, hostport = text.rpartition("@")
        host, sep, port = hostport.rpartition(":")
        if sep and _is_port(port) and not _host_error(host):
            user, _, password = auth.partition(":")
            readings["at"] = (host, int(port), user, password)
    # An IPv4 address followed by a port at the start is a host: no user name
    # looks like that, so host:port:user:pass wins over a user:pass@ reading
    # (an e-mail user name holds "@"). A dotted name there can be a user name
    # ("alice.example:1234:pw@gate.example.net:8080"), so that line keeps both
    # readings and is refused.
    if "hpup" in readings and _is_ipv4(parts[0]):
        readings.pop("at", None)
    if len(readings) == 1:
        line.host, line.port, line.username, line.password = next(iter(readings.values()))
        return line
    if readings:
        line.error = t("err.proxy_import.ambiguous_shape")
    else:
        line.error = t("err.proxy_import.unknown_shape")
    return line


def parse(text: str, default_kind: str = "socks5") -> list[Line]:
    """Every non-empty, non-comment line of ``text``, read. Duplicates inside
    the paste are marked against the first line with the same exit."""
    if default_kind not in ("socks5", "http"):
        raise ValueError(t("err.proxy_import.default_kind"))
    if len(text) > MAX_CHARS:
        raise ValueError(t("err.proxy_import.too_long", n=MAX_CHARS))
    out: list[Line] = []
    seen: dict[tuple[str, int, str, str], int] = {}
    for number, raw in enumerate(text.splitlines(), start=1):
        stripped = raw.strip().lstrip("﻿")
        if not stripped or stripped.startswith("#"):
            continue
        if len(out) >= MAX_LINES:
            raise ValueError(t("err.proxy_import.too_many", n=MAX_LINES))
        if m := _URL_RE.match(stripped):
            line = _parse_url(number, m["scheme"], m["rest"])
        else:
            line = _parse_plain(number, stripped, default_kind)
        if not line.error:
            line.error = _host_error(line.host)
        if not line.error and (line.password and not line.username):
            line.error = t("err.proxy_import.password_without_user")
        if line.error:
            # A refused line shows only its number and why: what was read as
            # its host can be a user name, a token or a password.
            line.host, line.port, line.username, line.password = "", 0, "", ""
        if not line.error:
            if (first := seen.get(line.key())) is not None:
                line.duplicate_of_line = first
            else:
                seen[line.key()] = number
        out.append(line)
    return out


def existing_keys(definitions: dict[int, dict[str, Any]]) -> dict[tuple[str, int, str, str], int]:
    """The key of every stored SOCKS5 or HTTP proxy, to its id."""
    keys: dict[tuple[str, int, str, str], int] = {}
    for proxy_id, d in sorted(definitions.items()):
        if d.get("kind") not in ("socks5", "http"):
            continue
        try:
            port = int(d.get("port") or 0)
        except (TypeError, ValueError):
            continue
        key = (str(d.get("host") or "").lower(), port, str(d.get("username") or ""), str(d.get("password") or ""))
        keys.setdefault(key, proxy_id)
    return keys


def mark_stored(lines: list[Line], stored: dict[tuple[str, int, str, str], int]) -> None:
    """Mark each line whose exit is already a stored proxy."""
    for line in lines:
        if not line.error and line.duplicate_of_line is None and (pid := stored.get(line.key())) is not None:
            line.duplicate_of_proxy = pid


def names(lines: list[Line], prefix: str, taken: set[str] | frozenset[str] = frozenset()) -> dict[int, str]:
    """A name for each good line, by line number, none of them in ``taken``
    (the names of the proxies already stored). A name holds no user name,
    since a seller's user name can carry an account or a session id.

    With a prefix: "<prefix> 1", "<prefix> 2", in order. Without one:
    "host:port", and "host:port #2" for the next line on the same server (a
    seller's gateway, a session user each)."""
    prefix = prefix.strip()[:60]
    used = {n.casefold() for n in taken}
    out: dict[int, str] = {}

    def first_free(base: str, first_suffix: bool) -> str:
        # The base is cut before the suffix goes on, so a long host still
        # gets a new name for each number: cut after, every name would be
        # the same 80 characters and this loop would never end.
        n = 1
        while True:
            suffix = f" {n}" if first_suffix else ("" if n == 1 else f" #{n}")
            name = base[: 80 - len(suffix)] + suffix
            if name.casefold() not in used:
                used.add(name.casefold())
                return name
            n += 1

    for line in lines:
        if not line.ok:
            continue
        if prefix:
            out[line.number] = first_free(prefix, True)
        else:
            out[line.number] = first_free(f"{line.host}:{line.port}", False)
    return out


def definition(line: Line, name: str, extra: dict[str, Any]) -> dict[str, Any]:
    """The body ``proxies.clean_definition`` reads for one good line."""
    return {
        **extra,
        "name": name,
        "kind": line.kind,
        "host": line.host,
        "port": line.port,
        "username": line.username,
        "password": line.password,
    }
