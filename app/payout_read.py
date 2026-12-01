"""Read a payout address that is set inside a running container (worker side).

Two narrow, catalog-driven primitives live here:

1. ``payout.address_read`` (``manual`` external wallets): runs a declared
   read-only command inside the container and returns only regex group 1
   (Mysterium's TequilAPI beneficiary, Anyone's anonrc ContactInfo).
2. ``payout.address_file`` (``minted`` wallets): reads a single keyfile from
   a declared ``docker.critical_volumes`` target via ``container.get_archive``,
   capped at a few KiB, parses JSON, extracts ONLY the named field, and
   validates it against ``onchain.address_looks_valid(chain, value)``. Raw file
   content and invalid/key-shaped values never leave the worker.

Both are read-only by construction: paths and commands come exclusively from
the catalog shipped in this image, never from a request.
"""

from __future__ import annotations

import concurrent.futures
import io
import json
import logging
import posixpath
import re
import tarfile
from typing import Any

from app import catalog, onchain, orchestrator

logger = logging.getLogger(__name__)

#: Seconds one container's read may take before it is reported as unread.
READ_TIMEOUT = 10

#: Largest keyfile payload accepted by ``payout.address_file`` (8 KiB).
MAX_ADDRESS_FILE_BYTES = 8 * 1024
#: Largest tar archive stream read for one keyfile (16 KiB, includes tar headers).
MAX_ADDRESS_FILE_ARCHIVE_BYTES = 16 * 1024

_pool = concurrent.futures.ThreadPoolExecutor(max_workers=4, thread_name_prefix="payout-read")


def readers(services: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """slug -> its declared command reader, for services that declare a well-formed one."""
    out: dict[str, dict[str, Any]] = {}
    for svc in services:
        spec = (svc.get("payout") or {}).get("address_read")
        if not isinstance(spec, dict):
            continue
        command, pattern = spec.get("command"), spec.get("pattern")
        if not (isinstance(command, list) and command and all(isinstance(p, str) for p in command)):
            continue
        if not isinstance(pattern, str):
            continue
        try:
            compiled = re.compile(pattern)
        except re.error:
            logger.warning("Ignoring %s payout.address_read: the pattern does not compile", svc.get("slug"))
            continue
        if compiled.groups < 1:
            continue
        out[svc["slug"]] = {"command": command, "pattern": compiled}
    return out


def file_readers(services: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """slug -> its declared keyfile reader, enforced against ``critical_volumes`` and ``onchain.CHAINS``."""
    out: dict[str, dict[str, Any]] = {}
    for svc in services:
        payout = svc.get("payout") or {}
        spec = payout.get("address_file")
        if not isinstance(spec, dict):
            continue
        slug = svc.get("slug") or ""
        if catalog.validate_payout_address_file(svc, f"{slug}.yml"):
            logger.warning("Ignoring invalid %s payout.address_file declaration", slug)
            continue
        out[slug] = {
            "path": posixpath.normpath(spec["path"]),
            "format": spec["format"],
            "field": spec["field"],
            "chain": str(payout["chain"]).lower(),
        }
    return out


def extract(output: bytes | str | None, pattern: re.Pattern[str]) -> str | None:
    text = output.decode(errors="replace") if isinstance(output, bytes) else (output or "")
    match = pattern.search(text)
    return match.group(1) if match else None


def _lookup_json_field(data: dict[str, Any], field: str) -> Any:
    if field in data:
        return data[field]
    current: Any = data
    for part in field.split("."):
        if not isinstance(current, dict) or part not in current:
            return None
        current = current[part]
    return current


def extract_file(raw: bytes, fmt: str, field: str, chain: str) -> str | None:
    """Extract and validate a single public address from a bounded keyfile payload.

    Returns ``None`` on any parse error, missing field, non-string value, or
    address that fails ``onchain.address_looks_valid(chain, value)``. Raw file
    bytes and rejected values are never returned or logged.
    """
    if fmt != "json" or len(raw) > MAX_ADDRESS_FILE_BYTES:
        return None
    try:
        parsed = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError, ValueError):
        return None
    if not isinstance(parsed, dict):
        return None
    value = _lookup_json_field(parsed, field)
    if not isinstance(value, str):
        return None
    candidate = value.strip()
    if not candidate or not onchain.address_looks_valid(chain, candidate):
        return None
    return candidate


def _read_one(container: Any, reader: dict[str, Any]) -> str | None:
    code, output = container.exec_run(reader["command"])
    if code != 0:
        return None
    return extract(output, reader["pattern"])


def _read_one_file(container: Any, reader: dict[str, Any]) -> str | None:
    stream, _stat = container.get_archive(reader["path"])
    chunks: list[bytes] = []
    size = 0
    try:
        for chunk in stream:
            size += len(chunk)
            if size > MAX_ADDRESS_FILE_ARCHIVE_BYTES:
                return None
            chunks.append(chunk)
    finally:
        close = getattr(stream, "close", None)
        if callable(close):
            close()

    try:
        with tarfile.open(fileobj=io.BytesIO(b"".join(chunks)), mode="r:*") as tf:
            members = tf.getmembers()
            if len(members) != 1:
                return None
            member = members[0]
            # Never follow symlinks, hardlinks, devices or directories.
            if not member.isfile() or member.size > MAX_ADDRESS_FILE_BYTES:
                return None
            extracted = tf.extractfile(member)
            if extracted is None:
                return None
            payload = extracted.read(MAX_ADDRESS_FILE_BYTES + 1)
    except (tarfile.TarError, OSError, EOFError):
        return None

    return extract_file(payload, reader["format"], reader["field"], reader["chain"])


def read_all(services: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """One row per running managed copy of a service that declares a reader.

    ``address`` is None when the read ran and found nothing, and ``error`` says
    why when it could not run (or ``"unreadable"`` when a minted keyfile could
    not be parsed or its extracted field failed address validation). Neither is
    ever "no address": the UI shows both as not checked / minted.
    """
    rows: list[dict[str, Any]] = []
    cmd_readers = readers(services)
    keyfile_readers = file_readers(services)

    for slug, reader in sorted(cmd_readers.items()):
        try:
            copies = orchestrator.service_instances(slug)
        except Exception as exc:  # noqa: BLE001 - one service never fails the rest
            logger.warning("Could not list %s containers for the payout read: %s", slug, exc)
            continue
        for container in copies:
            if getattr(container, "status", "") != "running":
                continue
            row: dict[str, Any] = {"slug": slug, "instance": orchestrator._instance_of(container), "address": None}
            try:
                row["address"] = _pool.submit(_read_one, container, reader).result(timeout=READ_TIMEOUT)
            except concurrent.futures.TimeoutError:
                row["error"] = "timed out"
            except Exception as exc:  # noqa: BLE001
                logger.warning("Payout address read failed for %s: %s", slug, exc)
                row["error"] = "read failed"
            rows.append(row)

    for slug, reader in sorted(keyfile_readers.items()):
        if slug in cmd_readers:
            continue
        try:
            copies = orchestrator.service_instances(slug)
        except Exception as exc:  # noqa: BLE001 - one service never fails the rest
            logger.warning("Could not list %s containers for the payout file read: %s", slug, exc)
            continue
        for container in copies:
            if getattr(container, "status", "") != "running":
                continue
            row = {"slug": slug, "instance": orchestrator._instance_of(container), "address": None}
            try:
                address = _pool.submit(_read_one_file, container, reader).result(timeout=READ_TIMEOUT)
                if address is None:
                    row["error"] = "unreadable"
                else:
                    row["address"] = address
            except concurrent.futures.TimeoutError:
                row["error"] = "timed out"
            except Exception as exc:  # noqa: BLE001
                logger.warning("Payout address file read failed for %s: %s", slug, type(exc).__name__)
                row["error"] = "unreadable"
            rows.append(row)

    return rows
