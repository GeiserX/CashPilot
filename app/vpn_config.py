"""Read a WireGuard .conf for a VPN egress (docs/proxies.md, "WireGuard").

The owner pastes or drops the file their VPN provider gives them. The UI and
the worker both read it here, and nothing else reads it: the worker never runs
wg-quick, and it hands the tunnel a clean file for ``wg setconf`` that holds
only keys, never a command.

An allowlist, not a blocklist. Every section and key is one this module knows;
a known key that would do harm is refused by name and anything else by its
line number, so a file that wg-quick would run a command
from (PreUp, PostUp, PreDown, PostDown) or that would change how the tunnel
routes (Table, FwMark, SaveConfig) never gets as far as the tunnel. An error
names the key or the line number, never a value, since the file holds a
private key.

What is kept, and how:

- [Interface] PrivateKey (required); Address: the first IPv4 address, as /32
  (a wider prefix would put a route on wg0 that hides the container network),
  IPv6 addresses dropped since the tunnel runs on IPv4; DNS: the first IPv4
  resolver (names and IPv6 dropped); MTU 1280..1500, 1420 when absent;
  ListenPort ignored.
- Exactly one [Peer]: PublicKey (required), PresharedKey, Endpoint (an IPv4
  address or a host name, and a port; the worker resolves a name to IPv4),
  AllowedIPs (must send every IPv4 address through the tunnel: the tunnel
  routes 0.0.0.0/0 and ::/0 itself), PersistentKeepalive (25 when absent or
  off, so a NAT on the way keeps the tunnel open and a stale tunnel shows).
"""

from __future__ import annotations

import base64
import binascii
import ipaddress
import re
from dataclasses import dataclass
from typing import Any

from app.i18n import t

#: The largest file read. A provider's file is well under 1 KB.
MAX_BYTES = 16_384
DEFAULT_MTU = 1420
DEFAULT_KEEPALIVE = 25

_HOST_RE = re.compile(r"^[A-Za-z0-9.-]{1,253}$")
#: wg-quick keys that run a command, by their lower-case name.
_HOOKS = {"preup": "PreUp", "postup": "PostUp", "predown": "PreDown", "postdown": "PostDown"}
#: wg-quick keys that change how the tunnel routes or what it writes; the tunnel sets these itself.
_OURS = {"table": "Table", "fwmark": "FwMark", "saveconfig": "SaveConfig"}
_INTERFACE_KEYS = {"privatekey", "address", "dns", "mtu", "listenport"}
_PEER_KEYS = {"publickey", "presharedkey", "endpoint", "allowedips", "persistentkeepalive"}
#: Where a DNS server or an interface address cannot be: nothing would answer
#: there, or (loopback) it would never go into the tunnel.
_NOT_UNICAST = [
    ipaddress.ip_network(n) for n in ("0.0.0.0/8", "127.0.0.0/8", "169.254.0.0/16", "224.0.0.0/4", "240.0.0.0/4")
]


class VpnConfigError(ValueError):
    """A file the owner has to fix; the message names the key or line, never a value."""


@dataclass(frozen=True)
class WireGuard:
    private_key: str
    address: str
    dns: str
    mtu: int
    peer_public_key: str
    preshared_key: str
    endpoint_host: str
    endpoint_port: int
    keepalive: int

    def summary(self) -> dict[str, Any]:
        """What the API may show: nothing that lets anyone use the tunnel."""
        return {
            "endpoint": f"{self.endpoint_host}:{self.endpoint_port}",
            "address": self.address,
            "dns": self.dns,
            "mtu": self.mtu,
            # Enough to tell two files apart, not the whole public key.
            "peer": self.peer_public_key[:8],
        }

    def setconf(self) -> str:
        """The file ``wg setconf`` reads: keys only. No Endpoint: cp-tunnel adds
        the address the worker resolved, so a moved endpoint needs no new file."""
        lines = ["[Interface]", f"PrivateKey = {self.private_key}", "", "[Peer]", f"PublicKey = {self.peer_public_key}"]
        if self.preshared_key:
            lines.append(f"PresharedKey = {self.preshared_key}")
        lines += ["AllowedIPs = 0.0.0.0/0, ::/0", f"PersistentKeepalive = {self.keepalive}", ""]
        return "\n".join(lines)


def _wg_key(value: str, what: str) -> str:
    try:
        raw = base64.b64decode(value, validate=True)
    except (binascii.Error, ValueError):
        raw = b""
    # Canonical only: base64 decoding ignores the low bits of the last
    # character, wg does not, and wg prints a key it refuses to the log.
    if len(value) != 44 or len(raw) != 32 or base64.b64encode(raw).decode() != value:
        raise VpnConfigError(t("err.vpn_config.bad_key", key=what))
    return value


def _unicast_v4(text: str) -> ipaddress.IPv4Address | None:
    try:
        addr = ipaddress.IPv4Address(text)
    except ValueError:
        return None
    if any(addr in n for n in _NOT_UNICAST) or addr == ipaddress.IPv4Address("255.255.255.255"):
        return None
    return addr


def _sections(text: str) -> list[tuple[str, list[tuple[int, str, str]]]]:
    if len(text.encode()) > MAX_BYTES:
        raise VpnConfigError(t("err.vpn_config.too_long", n=MAX_BYTES))
    out: list[tuple[str, list[tuple[int, str, str]]]] = []
    for number, raw in enumerate(text.splitlines(), start=1):
        # "#" starts a comment anywhere, as in wg(8); a key never holds one.
        line = raw.split("#", 1)[0].strip().lstrip("﻿")
        if not line:
            continue
        if line.startswith("[") and line.endswith("]"):
            name = line[1:-1].strip().lower()
            if name not in ("interface", "peer"):
                raise VpnConfigError(t("err.vpn_config.unknown_section", line=number))
            out.append((name, []))
            continue
        key, sep, value = line.partition("=")
        if not sep or not out:
            raise VpnConfigError(t("err.vpn_config.bad_line", line=number))
        out[-1][1].append((number, key.strip(), value.strip()))
    return out


def parse_wireguard(text: str) -> WireGuard:
    """Read a WireGuard .conf, or raise VpnConfigError naming what to fix."""
    if not isinstance(text, str) or not text.strip():
        raise VpnConfigError(t("err.vpn_config.empty"))
    sections = _sections(text)
    interfaces = [items for name, items in sections if name == "interface"]
    peers = [items for name, items in sections if name == "peer"]
    if len(interfaces) != 1:
        raise VpnConfigError(t("err.vpn_config.one_interface"))
    if len(peers) != 1:
        raise VpnConfigError(t("err.vpn_config.one_peer"))

    def read(items: list[tuple[int, str, str]], allowed: set[str]) -> dict[str, str]:
        found: dict[str, str] = {}
        for number, key, value in items:
            low = key.lower()
            # A message names a key from these lists only, never the file's own
            # text: an unknown "key" may be a pasted slice of a private key.
            if low in _HOOKS:
                raise VpnConfigError(t("err.vpn_config.runs_command", key=_HOOKS[low]))
            if low in _OURS:
                raise VpnConfigError(t("err.vpn_config.set_by_tunnel", key=_OURS[low]))
            if low not in allowed:
                raise VpnConfigError(t("err.vpn_config.unknown_key", line=number))
            # wg-quick joins repeated Address, DNS and AllowedIPs lines.
            found[low] = f"{found[low]},{value}" if low in found else value
        return found

    iface = read(interfaces[0], _INTERFACE_KEYS)
    peer = read(peers[0], _PEER_KEYS)

    private_key = _wg_key(iface.get("privatekey", ""), "PrivateKey")
    peer_public_key = _wg_key(peer.get("publickey", ""), "PublicKey")
    preshared_key = _wg_key(peer["presharedkey"], "PresharedKey") if peer.get("presharedkey") else ""

    address = ""
    for entry in (e.strip() for e in iface.get("address", "").split(",")):
        if not entry or ":" in entry:
            continue  # IPv6: the tunnel runs on IPv4
        if (addr := _unicast_v4(entry.split("/", 1)[0])) is None:
            raise VpnConfigError(t("err.vpn_config.bad_address"))
        address = f"{addr}/32"
        break
    if not address:
        raise VpnConfigError(t("err.vpn_config.no_ipv4_address"))

    dns = ""
    for entry in (e.strip() for e in iface.get("dns", "").split(",")):
        if entry and (addr := _unicast_v4(entry)) is not None:
            dns = str(addr)
            break

    mtu = DEFAULT_MTU
    if iface.get("mtu"):
        try:
            mtu = int(iface["mtu"])
        except ValueError:
            mtu = 0
        if not 1280 <= mtu <= 1500:
            raise VpnConfigError(t("err.vpn_config.bad_mtu"))

    endpoint = peer.get("endpoint", "")
    if endpoint.startswith("["):
        raise VpnConfigError(t("err.vpn_config.endpoint_ipv6"))
    host, sep, port = endpoint.rpartition(":")
    # ASCII digits only: str.isdigit() takes "²", which int() refuses.
    if not sep or not _HOST_RE.match(host) or not re.fullmatch(r"[0-9]{1,5}", port) or not 1 <= int(port) <= 65535:
        raise VpnConfigError(t("err.vpn_config.bad_endpoint"))
    if re.fullmatch(r"[0-9.]+", host) and _unicast_v4(host) is None:
        raise VpnConfigError(t("err.vpn_config.bad_endpoint"))

    routes = set()
    for entry in (e.strip() for e in peer.get("allowedips", "").split(",")):
        try:
            routes.add(ipaddress.ip_network(entry, strict=False))
        except ValueError:
            continue
    full = (
        ipaddress.ip_network("0.0.0.0/0") in routes
        or {
            ipaddress.ip_network("0.0.0.0/1"),
            ipaddress.ip_network("128.0.0.0/1"),
        }
        <= routes
    )
    if not full:
        raise VpnConfigError(t("err.vpn_config.not_full_tunnel"))

    keepalive = DEFAULT_KEEPALIVE
    value = peer.get("persistentkeepalive", "").lower()
    if value and value != "off":
        try:
            keepalive = int(value)
        except ValueError:
            keepalive = -1
        if not 0 <= keepalive <= 600:
            raise VpnConfigError(t("err.vpn_config.bad_keepalive"))
        keepalive = keepalive or DEFAULT_KEEPALIVE

    return WireGuard(
        private_key=private_key,
        address=address,
        dns=dns,
        mtu=mtu,
        peer_public_key=peer_public_key,
        preshared_key=preshared_key,
        endpoint_host=host,
        endpoint_port=int(port),
        keepalive=keepalive,
    )


_KEY_LINE = re.compile(r"^\s*(?:PrivateKey|PresharedKey)\s*=\s*([A-Za-z0-9+/=]{16,})", re.I | re.M)


def secret_values(text: str) -> list[str]:
    """What in a stored file must never be shown: the whole file and each
    private or preshared key in it, read even from a file that does not parse,
    so a message quoting one line still gets it masked."""
    if not text:
        return []
    return [text, *(m.group(1) for m in _KEY_LINE.finditer(text))]
