"""SQLite database layer for CashPilot.

Stores earnings history, user configuration, and deployment records.
DB file lives at /data/cashpilot.db (Docker volume mount) with a local
fallback to ./data/cashpilot.db for development.
"""

from __future__ import annotations

import asyncio
import contextlib
import contextvars
import json
import logging
import math
import os
import re
import secrets
import sqlite3
import time
import uuid
from collections.abc import AsyncIterator, Collection, Iterator, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, date, datetime, timedelta
from pathlib import Path
from typing import Any, Literal, NamedTuple

import aiosqlite

try:
    # aiosqlite internals the shared-connection guard relies on (_rollback_if_busy,
    # _BorrowedConnection); tests/test_shared_db_busy.py checks the rest.
    from aiosqlite.context import contextmanager as _awaitable_or_context
except ImportError as exc:  # pragma: no cover - only after an aiosqlite upgrade
    raise ImportError(
        f"aiosqlite {getattr(aiosqlite, '__version__', '?')} has no aiosqlite.context.contextmanager, which "
        "app/database.py's shared-connection guard uses (written against 0.22.1)"
    ) from exc
from cryptography.fernet import Fernet, InvalidToken

from app import catalog, earning_accounts, themes, usage, wallet_seed
from app.exchange_rates import HISTORY_DAYS, UNPRICED_BY_DESIGN
from app.i18n import t

_logger = logging.getLogger(__name__)

DB_DIR = Path(os.getenv("CASHPILOT_DATA_DIR", "/data"))
DB_PATH = DB_DIR / "cashpilot.db"

# ---------------------------------------------------------------------------
# Credential encryption (Fernet)
# ---------------------------------------------------------------------------

_FERNET_KEY_FILE = DB_DIR / ".fernet_key"

# Keys that contain secrets and must be encrypted at rest
SECRET_CONFIG_KEYS = {
    "password",
    "token",
    "auth_token",
    "access_token",
    "api_key",
    "secret_key",
    "session_cookie",
    "auth_cookie",
    "oauth_token",
    "brd_sess_id",
    "remember_web",
    "xsrf_token",
    # Added after an audit found the at-rest boundary was a naming convention
    # with nothing enforcing it: a collector argument called "cookie" or "seed"
    # was silently stored in plaintext. Matching is by suffix and reads are
    # backward compatible (a value without the "enc:" prefix is returned as-is),
    # so widening this list only affects new writes.
    "cookie",
    "credential",
    "bearer",
    "jwt",
    "passphrase",
    "secret",
    "seed",
    "mnemonic",
    "private_key",
    "keyfile",
    "refresh_token",
    # The optional supporter key (app/supporter_key.py): masked in GET /api/config
    # like every other secret, so it never crosses the wire after it is saved.
    "supporter_key",
}


def _is_secret_key(key: str) -> bool:
    """Return True if a config key holds a secret value (by suffix match)."""
    lower = key.lower()
    return any(lower.endswith(s) for s in SECRET_CONFIG_KEYS)


_TRUTHY = {"1", "true", "yes", "on"}

# Set when CASHPILOT_ENCRYPTION_KEY is present but not a usable Fernet key.
_fernet_key_error: str | None = None
# Set when the key could not be written to disk, i.e. it dies with this process.
_fernet_key_persist_error: str | None = None
_fernet_key_is_ephemeral = False

#: Where the key in use came from. ``file``: CASHPILOT_ENCRYPTION_KEY_FILE, a
#: file outside the data folder. ``env``: CASHPILOT_ENCRYPTION_KEY. ``data``:
#: ``<data>/.fernet_key``. ``generated``: minted by this process and written to
#: ``<data>/.fernet_key``. Settings shows it (app/routers/encryption_key.py).
KEY_SOURCE_FILE = "file"
KEY_SOURCE_ENV = "env"
KEY_SOURCE_DATA = "data"
KEY_SOURCE_GENERATED = "generated"
_fernet_key_source = KEY_SOURCE_DATA
#: The key in use, for the owner's one-time reveal and the copy check. Never logged.
_fernet_key_bytes = b""
#: CASHPILOT_ENCRYPTION_KEY as read at start, when valid. Never logged.
_env_key_bytes = b""

#: Starts with a key that cannot read the credentials already stored, on purpose.
ACCEPT_UNREADABLE_ENV = "CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS"


def key_file_env() -> str:
    """CASHPILOT_ENCRYPTION_KEY_FILE as set now, stripped; "" when unset."""
    return os.getenv("CASHPILOT_ENCRYPTION_KEY_FILE", "").strip()


def _read_external_key(path_text: str) -> tuple[bytes | None, str | None]:
    """The key in CASHPILOT_ENCRYPTION_KEY_FILE, or the reason it cannot be used."""
    path = Path(path_text)
    try:
        raw = path.read_text().strip()
    except (OSError, UnicodeDecodeError) as exc:
        return None, f"CASHPILOT_ENCRYPTION_KEY_FILE is {path}, but it could not be read ({exc})."
    if not raw:
        return None, f"CASHPILOT_ENCRYPTION_KEY_FILE is {path}, but the file is empty."
    try:
        Fernet(raw.encode())
    except (ValueError, TypeError) as exc:
        return None, (
            f"CASHPILOT_ENCRYPTION_KEY_FILE is {path}, but it does not hold a valid Fernet key "
            f"({exc or 'malformed'}). The file must hold only the key: 44 characters of urlsafe base64."
        )
    return raw.encode(), None


def _load_or_create_fernet() -> Fernet:
    """Resolve the key used to encrypt stored credentials.

    The first source that is set wins:

      1. ``CASHPILOT_ENCRYPTION_KEY_FILE``: a file outside the data folder (a
         Docker secret, or a file a secret manager's agent writes). It must
         hold a valid key: a missing or broken file stops the start, and
         CashPilot never falls back to another source or mints a key.
      2. ``<data>/.fernet_key``, when it exists.
      3. ``CASHPILOT_ENCRYPTION_KEY``. It is read on every start and never
         copied into the data folder, so the data folder alone cannot decrypt.
      4. A fresh key, written to ``<data>/.fernet_key``.

    The external file comes first because whoever sets it asked for the key to
    live outside the data folder. The data folder's file comes before the
    environment variable, as it always did: setting the variable on a running
    install must not swap its key. Whichever key wins, startup then checks it
    against the credentials already stored (verify_encryption_key_matches) and
    refuses a key that reads none of them.

    Note this is NOT ``CASHPILOT_SECRET_KEY``, which signs sessions and lives at
    ``<data>/.secret_key``. They are separate keys with separate jobs.
    """
    global _fernet_key_error, _fernet_key_persist_error, _fernet_key_is_ephemeral
    global _fernet_key_source, _fernet_key_bytes, _env_key_bytes

    env_raw = os.getenv("CASHPILOT_ENCRYPTION_KEY", "").strip()
    env_key: bytes | None = None
    env_invalid: str | None = None
    if env_raw:
        try:
            Fernet(env_raw.encode())
            env_key = env_raw.encode()
            _env_key_bytes = env_key
        except (ValueError, TypeError) as exc:
            # Do not quietly generate a replacement: that is the same silent
            # failure this function exists to remove. Record it and let startup
            # refuse.
            # Recorded, not raised yet: if a valid key file exists it wins, and a
            # malformed env value is then just as moot as a valid-but-different
            # one. Only promote this to a startup failure if we would actually
            # have to fall back to the environment.
            env_invalid = (
                f"CASHPILOT_ENCRYPTION_KEY is set but is not a valid Fernet key "
                f"({exc or 'malformed'}). It must be a urlsafe-base64 32-byte key, as "
                'produced by `python -c "from cryptography.fernet import Fernet; '
                'print(Fernet.generate_key().decode())"`.'
            )

    # 1. A key file outside the data folder, when one is named.
    if external := key_file_env():
        key, problem = _read_external_key(external)
        if key is None:
            # Never a fallback: a secret that did not mount must not start the
            # app on the data folder's key or on a new one.
            _fernet_key_error = f"{problem} Nothing was changed. Fix the file or unset the variable, then start again."
            _logger.error("%s", _fernet_key_error)
            return Fernet(Fernet.generate_key())
        if env_key and env_key != key:
            _logger.warning(
                "CASHPILOT_ENCRYPTION_KEY differs from the key in CASHPILOT_ENCRYPTION_KEY_FILE. "
                "The file wins; the variable is ignored."
            )
        _fernet_key_source = KEY_SOURCE_FILE
        _fernet_key_bytes = key
        return Fernet(key)

    # 2. An existing key file in the data folder.
    unusable: str | None = None
    try:
        if _FERNET_KEY_FILE.is_file():
            raw = _FERNET_KEY_FILE.read_text().strip()
            if raw:
                try:
                    fernet = Fernet(raw.encode())
                except (ValueError, TypeError) as exc:
                    unusable = f"it is not a valid Fernet key ({exc})"
                else:
                    if env_invalid:
                        _logger.warning(
                            "%s Ignoring it: the key already stored at %s wins.",
                            env_invalid,
                            _FERNET_KEY_FILE,
                        )
                    if env_key and env_key != raw.encode():
                        _logger.warning(
                            "CASHPILOT_ENCRYPTION_KEY differs from the key already stored "
                            "at %s. The stored key wins, because switching keys would make "
                            "every existing credential unreadable. To adopt the environment "
                            "key instead, remove the file and re-enter your credentials.",
                            _FERNET_KEY_FILE,
                        )
                    _fernet_key_source = KEY_SOURCE_DATA
                    _fernet_key_bytes = raw.encode()
                    return fernet
            # An empty file means no key was ever stored, so replacing it loses
            # nothing. Fall through and mint one.
    except OSError as exc:
        unusable = f"it could not be read ({exc})"

    if unusable:
        # Refuse rather than overwrite. Credentials already in the database were
        # encrypted under the key this file was meant to hold, so replacing it
        # destroys the only artifact that could still decrypt them.
        _fernet_key_error = (
            f"the key file {_FERNET_KEY_FILE} exists but {unusable}. Refusing to "
            "overwrite it: any credential already stored was encrypted under that "
            "key, and replacing the file would make them permanently unreadable. "
            "Restore the file from backup, or move it aside and re-enter your "
            "credentials."
        )
        _logger.error("%s", _fernet_key_error)
        # Return a working cipher so importing this module stays side-effect free;
        # startup refuses via verify_encryption_key_persisted().
        return Fernet(Fernet.generate_key())

    if env_invalid:
        # No usable file key, so the supplied value was the one that mattered.
        # Generating a replacement would silently discard whatever the user was
        # trying to restore.
        _fernet_key_error = env_invalid
        _logger.error("%s", _fernet_key_error)
        return Fernet(Fernet.generate_key())

    # 3. The environment variable: used as it is, never written to the data
    # folder. Written there, a copy of the folder would decrypt every
    # credential again, which is what setting it outside the folder avoids.
    if env_key:
        _fernet_key_source = KEY_SOURCE_ENV
        _fernet_key_bytes = env_key
        return Fernet(env_key)

    # 4. Mint one.
    key = Fernet.generate_key()
    _fernet_key_source = KEY_SOURCE_GENERATED
    _fernet_key_bytes = key
    try:
        DB_DIR.mkdir(parents=True, exist_ok=True)
        # Create with 0o600 up front rather than chmod-ing afterwards: writing
        # first would leave the key briefly readable to anyone, depending on umask.
        fd = os.open(_FERNET_KEY_FILE, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        try:
            os.write(fd, key)
        finally:
            os.close(fd)
        # An existing file keeps its old mode, so tighten it regardless.
        _FERNET_KEY_FILE.chmod(0o600)
        _logger.info("Generated a new credential-encryption key at %s", _FERNET_KEY_FILE)
    except OSError as exc:
        _fernet_key_persist_error = str(exc)
        _fernet_key_is_ephemeral = True
        _logger.error(
            "Could not persist the credential-encryption key to %s: %s. "
            "Credentials encrypted now will be unreadable after a restart.",
            _FERNET_KEY_FILE,
            exc,
        )
    return Fernet(key)


_fernet = _load_or_create_fernet()


def verify_encryption_key_persisted() -> None:
    """Raise unless the credential-encryption key will survive a restart.

    Call this from application startup, never at import time: ``app.database``
    is imported by the test suite with the default ``/data``, which does not
    exist on a development machine, so importing must stay side-effect free.

    Continuing with a key that cannot be persisted is not a kindness. Every
    credential stored during this run becomes undecryptable the moment the
    process restarts, and the symptom the user eventually sees is a provider
    auth failure, which points nowhere near the real cause.
    """
    if _fernet_key_error:
        raise RuntimeError(t("err.database.refusing_start_rather_than_encrypting", fernet_key_error=_fernet_key_error))

    if not _fernet_key_is_ephemeral:
        return

    if os.getenv("CASHPILOT_ALLOW_EPHEMERAL_KEY", "").strip().lower() in _TRUTHY:
        _logger.warning(
            "Running with an EPHEMERAL credential-encryption key because "
            "CASHPILOT_ALLOW_EPHEMERAL_KEY is set. Every stored credential will "
            "become unreadable when this process restarts."
        )
        return

    raise RuntimeError(
        t(
            "err.database.cannot_persist_credential_encryption_key",
            fernet_key_file=_FERNET_KEY_FILE,
            fernet_key_persist_error=_fernet_key_persist_error,
        )
    )


def _stored_ciphertexts(path: Path) -> Iterator[str]:
    """Encrypted values already in the database at ``path``, every one, lazily.

    The columns are found by name (``*_enc``, ``*_encrypted``, and the config
    table's values), so a column added later is checked with no change here.
    Never a sample: a sample can show that the key reads a value, but not that
    it reads none, and the one value it reads may be the last row.
    """
    conn = sqlite3.connect(path)
    try:
        tables = [row[0] for row in conn.execute("SELECT name FROM sqlite_master WHERE type = 'table'")]
        for table in tables:
            quoted = '"' + table.replace('"', '""') + '"'
            for column in conn.execute(f"PRAGMA table_info({quoted})"):
                name = str(column[1])
                if not (name.endswith(("_enc", "_encrypted")) or (table == "config" and name == "value")):
                    continue
                col = '"' + name.replace('"', '""') + '"'
                if table == "config":
                    # Only secret keys are stored encrypted (set_config); another
                    # setting may hold "enc:..." text as written.
                    rows = conn.execute(f"SELECT key, {col} FROM {quoted} WHERE {col} LIKE 'enc:%'")
                    values = (value for key, value in rows if _is_secret_key(str(key)))
                else:
                    values = (
                        value for (value,) in conn.execute(f"SELECT {col} FROM {quoted} WHERE {col} LIKE 'enc:%'")
                    )
                for value in values:
                    if isinstance(value, str):
                        yield value
    finally:
        conn.close()


def verify_encryption_key_matches() -> None:
    """Raise unless the key in use decrypts the credentials already stored.

    A restore that brought the database back without its key, a secret file
    that holds another install's key, or a key file moved aside: each starts
    on a key that reads nothing, and every provider login then fails with a
    cause nowhere in sight. So startup refuses when the database holds
    encrypted values and the key decrypts none of them. One that decrypts is
    enough: values left from an older key after the owner re-entered some
    credentials are a choice the owner made, not this mistake.

    A key minted by this process is removed again before the refusal, so the
    data folder is as it was and the next start does not pick the wrong key
    up from it. ``CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS=true`` starts anyway,
    for an owner who lost the key and will enter the credentials again.

    Synchronous, before the database is opened for the app. Call it from
    startup, after verify_encryption_key_persisted.
    """
    if not DB_PATH.is_file():
        return
    tried = 0
    try:
        for value in _stored_ciphertexts(DB_PATH):
            tried += 1
            try:
                _fernet.decrypt(value[len(_ENC_PREFIX) :].encode())
            except InvalidToken:
                continue
            return
    except sqlite3.DatabaseError as exc:
        # Not this check's to judge: init_db reports a broken database itself.
        _logger.warning("Could not check the encryption key against the stored credentials: %s", exc)
        return
    if not tried:
        return
    source = {
        KEY_SOURCE_FILE: f"the file named by CASHPILOT_ENCRYPTION_KEY_FILE ({key_file_env()})",
        KEY_SOURCE_ENV: "CASHPILOT_ENCRYPTION_KEY",
        KEY_SOURCE_DATA: str(_FERNET_KEY_FILE),
        KEY_SOURCE_GENERATED: f"a new key, because no key was found ({_FERNET_KEY_FILE} is missing)",
    }[_fernet_key_source]
    if os.getenv("CASHPILOT_ACCEPT_UNREADABLE_CREDENTIALS", "").strip().lower() in _TRUTHY:
        _logger.warning(
            "The credential-encryption key in use (%s) decrypts none of the %d stored credentials checked. "
            "Starting anyway because %s is set: enter those credentials again, then unset it.",
            source,
            tried,
            ACCEPT_UNREADABLE_ENV,
        )
        return
    removed = ""
    if _fernet_key_source == KEY_SOURCE_GENERATED:
        with contextlib.suppress(OSError):
            _FERNET_KEY_FILE.unlink()
            removed = f" The new key was not kept: {_FERNET_KEY_FILE} is as it was before this start."
    raise RuntimeError(
        f"The credential-encryption key in use comes from {source}, and it decrypts none of the "
        f"{tried} stored credentials checked. This database was encrypted with another key. "
        "Supply the original key (CASHPILOT_ENCRYPTION_KEY_FILE, CASHPILOT_ENCRYPTION_KEY or "
        f"{_FERNET_KEY_FILE}) and start again.{removed} If that key is lost for good, set "
        f"{ACCEPT_UNREADABLE_ENV}=true to start anyway, enter your credentials again, then unset it."
    )


def encryption_key_status() -> dict[str, Any]:
    """Where the key comes from, and whether a copy still sits in the data folder. Never the key.

    ``removable``: the data folder's file can go, because the same key also
    comes from outside it (CASHPILOT_ENCRYPTION_KEY_FILE, or an equal
    CASHPILOT_ENCRYPTION_KEY that takes over once the file is gone). The key
    file is read again here, not trusted from startup: a secret unmounted
    since then would leave the data folder's copy as the only one. A key file
    inside the data folder is not outside it, and may be the copy itself.
    """
    copy = "none"
    try:
        if _FERNET_KEY_FILE.is_file():
            stored = _FERNET_KEY_FILE.read_text().strip().encode()
            copy = "same" if stored == _fernet_key_bytes else "different"
    except (OSError, UnicodeDecodeError):
        copy = "unreadable"
    source = KEY_SOURCE_DATA if _fernet_key_source == KEY_SOURCE_GENERATED else _fernet_key_source
    env_same = source == KEY_SOURCE_DATA and bool(_env_key_bytes) and _env_key_bytes == _fernet_key_bytes
    file_outside = inside = False
    if source == KEY_SOURCE_FILE:
        path = Path(key_file_env())
        try:
            inside = path.resolve().is_relative_to(_FERNET_KEY_FILE.parent.resolve())
        except OSError:
            inside = True
        file_outside = not inside and _read_external_key(str(path))[0] == _fernet_key_bytes
    return {
        "source": source,
        "file": key_file_env() if source == KEY_SOURCE_FILE else None,
        # The named key file sits in the data folder, so a copy of it holds the key.
        "file_inside": inside,
        "data_file": str(_FERNET_KEY_FILE),
        "data_copy": copy,
        "env_same": env_same,
        "outside": (file_outside or source == KEY_SOURCE_ENV) and copy == "none",
        "removable": copy == "same" and (file_outside or env_same),
    }


def encryption_key_value() -> str:
    """The key in use, for the owner's reveal only. Callers audit first and never log it."""
    return _fernet_key_bytes.decode()


def remove_data_folder_key() -> None:
    """Delete ``<data>/.fernet_key`` once the same key also comes from outside the data folder.

    Refused unless encryption_key_status says ``removable``: a file holding
    another key may be the only copy some stored values need, and with no
    outside source the file is the only copy of the key in use.
    """
    if not encryption_key_status()["removable"]:
        raise ValueError(
            "The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted."
        )
    _FERNET_KEY_FILE.unlink()


# Mirrors worker_api._AUTH_FAILURE_DISCARD_AFTER. Named rather than inlined so
# the number in the operator-facing message above cannot drift away from the
# behaviour it describes; a test asserts the two agree.
_WORKER_KEY_DISCARD_AFTER = 10


_ENC_PREFIX = "enc:"


def encrypt_value(value: str) -> str:
    """Encrypt a string value, returning an 'enc:' prefixed token."""
    return _ENC_PREFIX + _fernet.encrypt(value.encode()).decode()


class _ConfigDict(dict[str, Any]):
    """Config mapping returned by ``get_config()`` that also tracks unreadable secret keys."""

    unreadable_keys: frozenset[str] = frozenset()


def _decrypt_checked(value: str) -> tuple[str, bool]:
    """Decrypt an 'enc:' prefixed token back to plaintext, returning ``(plaintext, ok)``."""
    if not value.startswith(_ENC_PREFIX):
        return value, True  # Not encrypted (legacy data)
    try:
        return _fernet.decrypt(value[len(_ENC_PREFIX) :].encode()).decode(), True
    except InvalidToken:
        # Deliberately ERROR, not WARNING: this is unattended software, and the
        # downstream symptom is a provider auth failure that points nowhere near
        # the real cause.
        _logger.error(
            "Failed to decrypt a stored credential: the credential-encryption key "
            "(CASHPILOT_ENCRYPTION_KEY / %s) does not match the key this value was "
            "encrypted with. This is NOT a bad credential and NOT CASHPILOT_SECRET_KEY, "
            "which only signs sessions. Restore the original encryption key to recover, "
            "or re-enter the affected credentials.",
            _FERNET_KEY_FILE,
        )
        return "", False


def decrypt_value(value: str) -> str:
    """Decrypt an 'enc:' prefixed token back to plaintext."""
    text, _ = _decrypt_checked(value)
    return text


_SCHEMA = """
CREATE TABLE IF NOT EXISTS earnings (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    platform   TEXT    NOT NULL,
    balance    REAL    NOT NULL,
    currency   TEXT    NOT NULL DEFAULT 'USD',
    date       TEXT    NOT NULL,
    -- USD per 1 unit of `currency` when this reading was taken (so USD rows store
    -- 1.0). Rates are only cached live, so without storing it here the historical
    -- value of a non-USD balance (MYST, GRASS, ...) cannot be reconstructed later at
    -- any accuracy — which is what a net-profit or tax export needs. NULL only when
    -- the rate was genuinely unavailable, never a guess.
    fx_rate_usd REAL,
    -- WHO took this reading. 'server' is this CashPilot's own collectors; a
    -- paired client pushing its history uses its own worker client_id.
    --
    -- Load-bearing, not bookkeeping. A balance is a RUNNING TOTAL and earnings
    -- are the delta between CONSECUTIVE readings. Two samplers of one provider
    -- account interleaved into a single series oscillate -- server 10, desktop
    -- 9, server 11, desktop 10 -- and because a drop clamps to zero, the total
    -- comes out SYSTEMATICALLY UNDERSTATED while looking entirely plausible.
    -- Unmapped streams therefore keep separate deltas. Owner mappings first
    -- elect one reading per UTC day, then difference those winners.
    source     TEXT    NOT NULL DEFAULT 'server',
    account_id TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    -- A running total that never falls, for a provider whose balance drops by
    -- itself when it settles (Mysterium, issue #488): everything earned since
    -- CashPilot first read each node. Earned figures difference THIS when two
    -- consecutive readings both carry it, so a settlement is not a drop. NULL
    -- for every other provider, and for rows written before it existed.
    earned     REAL,
    -- The payout address this reading was taken for, when the collector reads
    -- the balance BY that address (a pool keyed by your payout address). NULL
    -- when the collector does not know it, and '' when the address changed
    -- during the day, so the day's readings belong to no single address.
    payout_address TEXT,
    -- The lowest balance read during the day. The row keeps only the LAST
    -- reading, which would hide a payout that dropped the balance and a
    -- refill the same day. NULL when the day's earlier readings are unknown
    -- (rows written before this column existed).
    daily_low  REAL
);
-- Each node's own figures, for a provider read node by node (issue #488).
-- Kept per node so a node that one collection could not read still counts
-- with what it last said, instead of its whole lifetime vanishing for an hour
-- and coming back as a day's earnings. `baseline` is the lifetime when
-- CashPilot first read the node: what it earned before then is lifetime, not
-- earnings of the day it was first seen.
CREATE TABLE IF NOT EXISTS node_earnings (
    platform   TEXT NOT NULL,
    node       TEXT NOT NULL,
    balance    REAL NOT NULL,
    lifetime   REAL NOT NULL,
    baseline   REAL NOT NULL,
    currency   TEXT NOT NULL,
    -- The node's own settlement history, summed in any one unit: what reached
    -- the wallet and what the provider kept as fees. Only their ratio is used,
    -- to net the settled amount (lifetime and balance are gross). NULL until a
    -- history has been read.
    settled_net  REAL,
    settled_fees REAL,
    first_seen TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at TEXT NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (platform, node)
);
-- NOTE: the (platform, source, account_id, date) unique index is created in the MIGRATION,
-- not here. On an upgraded volume `CREATE TABLE IF NOT EXISTS earnings` is a
-- no-op, so an index declared here would reference `source` before the ALTER
-- adds it and every upgrade would fail on "no such column: source". The
-- existing fx-migration test models exactly that volume and caught it.

-- updated_at exists so a credential's AGE is knowable. Several collectors use
-- values copied out of a browser and some expire in hours; without a timestamp
-- the UI cannot say "this will stop working tonight" before it does, and a dead
-- collector looks identical to a provider outage.
-- updated_at is nullable with no default, deliberately, and this must MATCH
-- what an upgraded volume gets. SQLite's ALTER TABLE ADD COLUMN cannot add a
-- NOT NULL column without a default, and adding a default would back-fill --
-- which is exactly the thing the migration refuses to do, because stamping
-- every existing credential with the moment of the upgrade once made a
-- Bytelixir cookie that had expired days earlier report as fresh.
--
-- So a fresh install had NOT NULL DEFAULT (datetime('now')) and an upgraded one
-- had a plain nullable column, permanently. Nothing broke today because both
-- writers set the value explicitly — but the next writer to rely on the default
-- would store NULL on upgraded volumes only, and the credential-age report
-- filters WHERE updated_at IS NOT NULL, so those keys would quietly vanish from
-- it. A bug that only appears on volumes older than a given release is the
-- hardest kind to reproduce from a report (CashPilot-f62).
--
-- NULL is also the honest value: it means "nobody recorded when this was set",
-- which is what both consumers already assume.
CREATE TABLE IF NOT EXISTS config (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TEXT
);

-- Internal outcome, independent of owner-writable settings.
CREATE TABLE IF NOT EXISTS collection_status (
    id        INTEGER PRIMARY KEY CHECK (id = 1),
    succeeded INTEGER NOT NULL CHECK (succeeded IN (0, 1))
);

-- spec_encrypted holds the FULL resolved container spec as it was actually
-- deployed (image, env, volumes, ports, command, resources), Fernet-encrypted
-- because env carries credentials. Without it a redeploy has to rebuild the
-- spec from the catalog and silently produces a different container whenever
-- the running one diverged - which is how node identities get orphaned.
-- env_vars_encrypted predates this and was never written; spec_encrypted
-- supersedes it.
CREATE TABLE IF NOT EXISTS deployments (
    slug               TEXT PRIMARY KEY,
    container_id       TEXT NOT NULL,
    env_vars_encrypted TEXT NOT NULL DEFAULT '',
    spec_encrypted     TEXT NOT NULL DEFAULT '',
    deployed_at        TEXT NOT NULL DEFAULT (datetime('now')),
    status             TEXT NOT NULL DEFAULT 'running'
);

-- The spec each WORKER was deployed with. deployments.spec_encrypted is one
-- row per service for the whole fleet, and a service's env is not the same on
-- every machine: two Storj nodes advertise different addresses and allocate
-- different space, two Honeygain devices carry different names. A redeploy
-- that read the fleet-wide row rebuilt one machine's node with another
-- machine's address, and the satellites then dialled the wrong node.
CREATE TABLE IF NOT EXISTS deployment_specs (
    slug           TEXT    NOT NULL,
    worker_id      INTEGER NOT NULL,
    spec_encrypted TEXT    NOT NULL,
    deployed_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    -- The spec this one replaced, until every copy runs the new one: a copy
    -- whose replacement failed still runs it (identity ledger, issue #740).
    prior_spec_encrypted TEXT,
    PRIMARY KEY (slug, worker_id)
);

-- A Desktop removal can keep the wallet while forgetting its deployment.
-- Hold any unconfirmed legacy phrases outside the active deploy records.
CREATE TABLE IF NOT EXISTS retained_wallet_phrases (
    slug               TEXT    NOT NULL,
    worker_id          INTEGER NOT NULL,
    phrases_encrypted  TEXT    NOT NULL,
    PRIMARY KEY (slug, worker_id)
);

-- Services the user added from an image reference (app/custom_services.py).
-- The whole definition is one Fernet-encrypted JSON blob, like a deployment
-- spec: its env holds credentials, and encrypting all of it means no value
-- depends on the user ticking "secret" to be safe at rest.
CREATE TABLE IF NOT EXISTS custom_services (
    slug                 TEXT PRIMARY KEY,
    definition_encrypted TEXT NOT NULL,
    created_at           TEXT NOT NULL DEFAULT (datetime('now')),
    updated_at           TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Slugs of deleted custom services. A slug names the container and the data
-- volume, and a box may still hold that volume, so a new service must never
-- get a slug a deleted one had and mount its data.
CREATE TABLE IF NOT EXISTS custom_service_tombstones (
    slug       TEXT PRIMARY KEY,
    deleted_at TEXT NOT NULL DEFAULT (datetime('now'))
);

-- Settings brought over from another tool (app/importers), one row per
-- service, kept so the owner can deploy them to more workers later. The env is
-- one Fernet-encrypted JSON blob: it holds the credentials. The pasted files
-- themselves are never stored.
CREATE TABLE IF NOT EXISTS import_drafts (
    slug          TEXT PRIMARY KEY,
    source        TEXT NOT NULL,
    env_encrypted TEXT NOT NULL,
    imported_at   TEXT NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS users (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    username   TEXT    NOT NULL UNIQUE,
    password   TEXT    NOT NULL,
    role       TEXT    NOT NULL DEFAULT 'viewer',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    -- Declared here as well as in the migration below, so a FRESH install does
    -- not run an ALTER TABLE it never needed. Found by the startup log added in
    -- CashPilot-sfbh: a brand-new database reported "Migrations applied this
    -- boot: users.password_changed_at", which is exactly the noise that makes an
    -- operator stop reading migration output.
    --
    -- Safe both ways: CREATE TABLE IF NOT EXISTS is a no-op on an existing
    -- database, so it still gets the column from the migration. (Unlike adding
    -- an INDEX here, which runs on existing tables and fails on a column they do
    -- not have yet -- that mistake broke the upgrade path twice.)
    password_changed_at REAL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS workers (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    client_id       TEXT    NOT NULL UNIQUE,
    name            TEXT    NOT NULL DEFAULT '',
    url             TEXT    NOT NULL DEFAULT '',
    status          TEXT    NOT NULL DEFAULT 'online',
    containers      TEXT    NOT NULL DEFAULT '[]',
    apps            TEXT    NOT NULL DEFAULT '[]',
    system_info     TEXT    NOT NULL DEFAULT '{}',
    last_heartbeat  TEXT,
    api_key_enc     TEXT,
    key_confirmed   INTEGER NOT NULL DEFAULT 0,
    key_issued_at   TEXT,
    registered_at   TEXT    NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS user_preferences (
    user_id             INTEGER PRIMARY KEY,
    setup_mode          TEXT    NOT NULL DEFAULT 'fresh',
    selected_categories TEXT    NOT NULL DEFAULT '[]',
    timezone            TEXT    NOT NULL DEFAULT 'UTC',
    setup_completed     INTEGER NOT NULL DEFAULT 0,
    -- An id from app/themes.json. NULL = never chosen, so the default applies.
    -- Nullable with no default so fresh and upgraded match.
    theme               TEXT,
    -- A locale from app/i18n (NAMES). NULL = never chosen, or set back to
    -- automatic, so the browser's language applies.
    language            TEXT,
    created_at          TEXT    NOT NULL DEFAULT (datetime('now')),
    updated_at          TEXT    NOT NULL DEFAULT (datetime('now')),
    FOREIGN KEY(user_id) REFERENCES users(id) ON DELETE CASCADE
);

-- Confirmed payouts and balance drops awaiting confirmation.
CREATE TABLE IF NOT EXISTS payouts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    platform     TEXT    NOT NULL,
    amount       REAL    NOT NULL,
    currency     TEXT    NOT NULL DEFAULT 'USD',
    -- USD per 1 unit of `currency` WHEN THE PAYOUT LANDED, mirroring the
    -- earnings table. A MYST payout valued at today's rate would silently
    -- restate history every time the token moves.
    fx_rate_usd  REAL,
    -- 0 until a human says this really was a payout. A balance also falls for
    -- provider corrections and reset sessions, and recording a guess as income
    -- corrupts lifetime-earned in a way the user cannot see.
    confirmed    INTEGER NOT NULL DEFAULT 0,
    method       TEXT    NOT NULL DEFAULT '',
    detected_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    confirmed_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_payouts_platform ON payouts(platform, confirmed);

-- Alerts worth a human's attention (collector failures today; container crashes and
-- earnings flatlines later). Persisted rather than kept in memory so they survive a
-- restart: passive income is unattended, and an alert that only exists in a running
-- process is an alert nobody ever sees.
CREATE TABLE IF NOT EXISTS alerts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT    NOT NULL,
    subject    TEXT    NOT NULL,
    message    TEXT    NOT NULL DEFAULT '',
    -- What KIND of failure the message describes: 'auth' | 'transient' |
    -- 'shape', or NULL when the collector could not tell. NULL means unknown,
    -- never transient -- the UI renders unknown as a plain failure, not as
    -- "will self-heal" (CashPilot-5bdm).
    category   TEXT,
    push_pending INTEGER NOT NULL DEFAULT 0,
    refused_at TEXT,
    account_evidence TEXT,
    created_at TEXT    NOT NULL DEFAULT (datetime('now'))
);

-- worker_id and instance: the worker a start/stop/restart/remove was sent to,
-- and the copy it named (NULL: every copy, as a deploy or a removal does).
-- NULL worker for check events and for rows written before the columns existed.
CREATE TABLE IF NOT EXISTS health_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    slug       TEXT    NOT NULL,
    event      TEXT    NOT NULL,
    detail     TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL DEFAULT (datetime('now')),
    worker_id  INTEGER,
    instance   INTEGER
);

-- Durable per-user session-revocation epochs. A signed session cookie whose iat
-- predates a user's revoked_before is rejected. DELIBERATELY has no FOREIGN KEY to
-- users: when a user is deleted the revocation MUST outlive the row, so the deleted
-- account's still-valid 30-day cookies keep being rejected across UI restarts
-- (otherwise the in-memory epoch resets on restart and a deleted/demoted user's old
-- cookie regains their old role). Warmed into auth's in-memory epoch cache at startup.
CREATE TABLE IF NOT EXISTS session_revocations (
    user_id        INTEGER PRIMARY KEY,
    revoked_before REAL    NOT NULL
);

-- The (platform, SOURCE, date) unique index is created in the MIGRATION, not
-- here, and this must stay that way. _SCHEMA is replayed on EVERY startup, and
-- on an upgraded volume `CREATE TABLE IF NOT EXISTS earnings` is a no-op -- so
-- an index declared here names `source` before the ALTER has added it and
-- init_db dies with "no such column: source", taking the whole app down on
-- upgrade. I made that mistake twice; the fx-migration test catches it both
-- times.
--
-- Source is part of the key because two machines may legitimately report the
-- same platform on the same day -- the normal case once a client pushes its
-- history -- while one machine reporting a platform twice for one day is still
-- a duplicate to be upserted away.

CREATE INDEX IF NOT EXISTS idx_earnings_created
    ON earnings (created_at);

CREATE INDEX IF NOT EXISTS idx_earnings_date
    ON earnings (date);

CREATE INDEX IF NOT EXISTS idx_workers_status
    ON workers (status);

CREATE INDEX IF NOT EXISTS idx_health_events_slug
    ON health_events (slug, created_at);

CREATE INDEX IF NOT EXISTS idx_health_events_created
    ON health_events (created_at);

CREATE INDEX IF NOT EXISTS idx_alerts_created
    ON alerts (created_at);

-- The per-day table the first usage panel kept (#497). The panel is now
-- hourly lines per container (usage_hourly), and the daily rows cannot be split
-- back into hours or containers, so they are dropped rather than kept unread.
DROP TABLE IF EXISTS usage_daily;

-- What each container used on each worker, per UTC hour (app/usage.py). Sums
-- plus sample counts, so an average is sum/n. Traffic is bytes over the
-- net_seconds the counted deltas cover, so the line is a rate and a half-hour
-- of readings is not drawn as half the traffic. NULL traffic means no reading
-- carried a usable delta, never zero traffic; an hour with no row at all is a
-- gap in the line.
CREATE TABLE IF NOT EXISTS usage_hourly (
    worker_id    INTEGER NOT NULL,
    container    TEXT    NOT NULL,
    hour         INTEGER NOT NULL,
    slug         TEXT    NOT NULL,
    -- Heartbeats that saw the container running. cpu_n or mem_n below it means
    -- a stats read failed that hour, so a total without it is a floor.
    beats        INTEGER NOT NULL DEFAULT 0,
    cpu_sum      REAL    NOT NULL DEFAULT 0,
    cpu_n        INTEGER NOT NULL DEFAULT 0,
    mem_sum      REAL    NOT NULL DEFAULT 0,
    mem_n        INTEGER NOT NULL DEFAULT 0,
    rx_bytes     INTEGER,
    tx_bytes     INTEGER,
    net_seconds  REAL    NOT NULL DEFAULT 0,
    -- Heartbeats where the container had no counters (host network).
    no_counters  INTEGER NOT NULL DEFAULT 0,
    -- Heartbeats whose traffic since the last reading was lost (stale baseline).
    traffic_lost INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, hour)
);

CREATE INDEX IF NOT EXISTS idx_usage_hourly_hour
    ON usage_hourly (hour);

-- The last cumulative network counters seen per container, so the next
-- heartbeat can be differenced. Persisted so a UI restart does not lose a
-- minute of every service's traffic; app/usage.py refuses baselines older
-- than an hour.
-- The user's word that a service's irreplaceable state is backed up, per box
-- (the payouts page). `state_id` is the worker's fingerprint of where that
-- state lived when it was confirmed (orchestrator.state_id); NULL when the
-- worker did not report one. `method` is 'manual' (the button) or 'export'
-- (a backup downloaded from CashPilot).
CREATE TABLE IF NOT EXISTS state_backups (
    slug         TEXT    NOT NULL,
    worker_id    INTEGER NOT NULL,
    state_id     TEXT,
    method       TEXT    NOT NULL DEFAULT 'manual',
    confirmed_at TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, worker_id)
);

-- Proxies an owner can run copies of services through (app/proxies.py,
-- docs/proxies.md). What the owner set, credentials included, is one Fernet
-- blob like a custom service; `state` holds only what CashPilot measured
-- (traffic used against the cap, the last exit IP seen), never a secret.
CREATE TABLE IF NOT EXISTS proxies (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    definition_encrypted TEXT    NOT NULL,
    state                TEXT    NOT NULL DEFAULT '{}',
    created_at           TEXT    NOT NULL DEFAULT (datetime('now'))
);

-- Which service runs through which proxy on which worker. stopped_by_cap is
-- 1 when the traffic cap stopped it, so a reset starts only those and never
-- one the owner stopped by hand. removing_since is set when the owner asked to
-- remove it and the worker has not confirmed yet (it timed out or was
-- unreachable); the row goes once the worker confirms. rename_pending is 1
-- while the copy still has the device name its original had before a
-- confirmed rename: the redeploy that renames it failed or was skipped, so the
-- service page offers it again. acknowledged is a JSON list of what its owner
-- acknowledged lowers its isolation (app/proxies.ACK_KEYS), sent again on every
-- rebuild of the copy; '[]' for none.
CREATE TABLE IF NOT EXISTS proxied_copies (
    proxy_id       INTEGER NOT NULL,
    worker_id      INTEGER NOT NULL,
    slug           TEXT    NOT NULL,
    stopped_by_cap INTEGER NOT NULL DEFAULT 0,
    removing_since TEXT,
    rename_pending INTEGER NOT NULL DEFAULT 0,
    acknowledged   TEXT    NOT NULL DEFAULT '[]',
    runs_alone     INTEGER,
    created_at     TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (proxy_id, worker_id, slug)
);

-- A device_link registration the provider asked to retry later (a new
-- ProxyRack UUID is unknown for about five minutes). The scheduler retries it
-- with backoff until it is on the account, the device is gone, or a day has
-- passed (gave_up = 1, and the user is told to add it by hand).
CREATE TABLE IF NOT EXISTS pending_device_links (
    slug        TEXT    NOT NULL,
    device_id   TEXT    NOT NULL,
    name        TEXT    NOT NULL DEFAULT '',
    attempts    INTEGER NOT NULL DEFAULT 0,
    first_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    next_at     TEXT    NOT NULL,
    gave_up     INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (slug, device_id)
);

CREATE TABLE IF NOT EXISTS usage_counters (
    worker_id    INTEGER NOT NULL,
    container_id TEXT    NOT NULL,
    rx_bytes     INTEGER NOT NULL,
    tx_bytes     INTEGER NOT NULL,
    seen_at      REAL    NOT NULL,
    PRIMARY KEY (worker_id, container_id)
);
-- Activity (app/activity.py, docs/activity.md): what each earner did on the
-- network, per 5-minute window. Opt-in per worker. Counts and socket peaks
-- only; no remote address is stored here. NULL counters mean the window had
-- no previous reading to difference against, never zero.
CREATE TABLE IF NOT EXISTS activity_samples (
    worker_id      INTEGER NOT NULL,
    container      TEXT    NOT NULL,
    window_end     INTEGER NOT NULL,
    status         TEXT    NOT NULL,
    reason         TEXT    NOT NULL DEFAULT '',
    members        TEXT    NOT NULL DEFAULT '[]',
    network_mode   TEXT    NOT NULL DEFAULT '',
    opens          INTEGER,
    passive_opens  INTEGER,
    attempt_fails  INTEGER,
    resets         INTEGER,
    udp_in         INTEGER,
    udp_out        INTEGER,
    est_max        INTEGER,
    syn_sent_max   INTEGER,
    udp_bound      INTEGER,
    listen_ports   TEXT    NOT NULL DEFAULT '[]',
    remotes_total  INTEGER,
    truncated      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, window_end)
);

CREATE INDEX IF NOT EXISTS idx_activity_samples_window
    ON activity_samples (window_end);

-- The sampled destinations themselves, with the remote address. Other
-- people's traffic: kept 24 hours, purged on every ingest and hourly.
CREATE TABLE IF NOT EXISTS activity_dest_raw (
    worker_id   INTEGER NOT NULL,
    container   TEXT    NOT NULL,
    window_end  INTEGER NOT NULL,
    dir         TEXT    NOT NULL,
    proto       TEXT    NOT NULL,
    ip          TEXT    NOT NULL,
    port        INTEGER NOT NULL,
    class       TEXT    NOT NULL,
    asn         TEXT    NOT NULL DEFAULT '',
    cc          TEXT    NOT NULL DEFAULT '',
    seen        INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_window
    ON activity_dest_raw (window_end);
CREATE INDEX IF NOT EXISTS idx_activity_dest_raw_container
    ON activity_dest_raw (worker_id, container, window_end);

-- Destinations folded per hour and dimension (port, network, country, class,
-- direction), so history outlives the raw rows without keeping an address.
-- Bounded: one row per distinct value of one dimension.
CREATE TABLE IF NOT EXISTS activity_hourly (
    worker_id  INTEGER NOT NULL,
    container  TEXT    NOT NULL,
    hour       INTEGER NOT NULL,
    dim        TEXT    NOT NULL CHECK (dim IN ('port', 'asn', 'cc', 'class', 'oclass', 'dir')),
    value      TEXT    NOT NULL,
    sightings  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (worker_id, container, hour, dim, value)
);

CREATE INDEX IF NOT EXISTS idx_activity_hourly_hour
    ON activity_hourly (hour);

-- Owner actions that guard something irreplaceable, and refusals of them
-- (app/step_up.py): a password step-up and its outcome, a worker refusing a
-- deploy onto another service's critical volume, the fleet key being revealed,
-- a critical volume deleted on purpose. Append-only: nothing updates a row.
-- `actor` is the username (or "api" for the admin key), `actor_uid` its id (0
-- for an API key, NULL when no user was involved). `detail` is a short reason,
-- never a secret or an env value.
CREATE TABLE IF NOT EXISTS audit_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    action      TEXT    NOT NULL,
    target      TEXT    NOT NULL DEFAULT '',
    outcome     TEXT    NOT NULL,
    actor       TEXT,
    actor_uid   INTEGER,
    worker_id   INTEGER,
    detail      TEXT    NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_audit_events_created
    ON audit_events (created_at);

-- One-time tokens a new server enrols with (app/enrollment.py), so its setup
-- command never carries the shared fleet key. Only the SHA-256 of a token is
-- kept. A token is claimed once, by one client id, inside its hour; the claim
-- creates that worker's row and key in the same transaction. `upgrade_mode` is
-- what the owner chose in the wizard and is written for the worker on claim.
-- `created_by` is users.id. Rows are kept after use: the wizard and the audit
-- read which worker a token enrolled.
CREATE TABLE IF NOT EXISTS enrollment_tokens (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    token_hash    TEXT    NOT NULL UNIQUE,
    name          TEXT    NOT NULL,
    upgrade_mode  TEXT    NOT NULL DEFAULT 'announce',
    created_by    INTEGER,
    created_at    TEXT    NOT NULL DEFAULT (datetime('now')),
    expires_at    TEXT    NOT NULL,
    used_at       TEXT,
    client_id     TEXT,
    revoked_at    TEXT
);

CREATE INDEX IF NOT EXISTS idx_enrollment_tokens_client
    ON enrollment_tokens (client_id);

-- Money waiting (app/obligations.py): what the household did with each
-- reminder, and the clock starts CashPilot saw. One row per (service, rule),
-- per install: the provider account is shared, so whoever handles it closes it
-- for everyone. `rule` is an obligations[].id, 'cash-out', 'credential:<field>'
-- or '*' (every rule of the service). anchor_at outlives the 400-day earnings
-- purge, which a 730-day clock needs. updated_by is users.id, NULL for the job.
CREATE TABLE IF NOT EXISTS obligation_state (
    slug            TEXT    NOT NULL,
    rule            TEXT    NOT NULL,
    anchor_at       TEXT,
    anchor_censored INTEGER NOT NULL DEFAULT 0,
    done_for        TEXT,
    done_at         TEXT,
    snoozed_until   TEXT,
    muted           INTEGER NOT NULL DEFAULT 0,
    updated_by      INTEGER,
    updated_at      TEXT    NOT NULL DEFAULT (datetime('now')),
    PRIMARY KEY (slug, rule)
);

-- The identity ledger (issue #740): the device names and ids CashPilot deployed
-- a service with, per box and per copy, kept after the service is removed so
-- the owner can see them and reuse one. A row is `active` while that copy runs
-- with it and `retired` once it is removed or redeployed with another value;
-- nothing deletes a row except the owner. Only values the catalog marks
-- `per_device` or `identifier` (never a secret) ever land here, and only from
-- the spec CashPilot itself sent: never from a container's logs or files.
-- `value_encrypted` is Fernet like every credential, which guards a leaked
-- database file but not a compromised UI (the key sits in the same /data); the
-- real control is that no secret is kept here and only the owner reads it.
-- `instance` is the copy: '1' the service, '2'.. its extra copies, 'p<id>' the
-- copy through proxy <id>. `kind` is 'env' (`name` is the env key); a later
-- kind keeps the hashes of exported state backups here too (#741), so one
-- ledger answers "which identities did this box ever have". Kind 'manual' is an
-- id the owner typed in (source and status 'manual'): never active, so nothing
-- that reads which box runs which id ever sees it.
-- `holders` counts the deploys in flight that share an unconfirmed hold
-- ('u<n>'): two deploys of the same ids to one copy write one hold, and the
-- hold ends with the last answer, not the first (issue #759). 1 elsewhere.
CREATE TABLE IF NOT EXISTS device_identities (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    slug            TEXT    NOT NULL,
    worker_id       INTEGER NOT NULL,
    instance        TEXT    NOT NULL DEFAULT '1',
    kind            TEXT    NOT NULL DEFAULT 'env',
    name            TEXT    NOT NULL,
    value_encrypted TEXT    NOT NULL,
    source          TEXT    NOT NULL DEFAULT 'deploy',
    status          TEXT    NOT NULL DEFAULT 'active',
    first_seen      TEXT    NOT NULL DEFAULT (datetime('now')),
    last_seen       TEXT    NOT NULL DEFAULT (datetime('now')),
    retired_at      TEXT,
    holders         INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_device_identities_slug
    ON device_identities (slug, worker_id);

-- What the automatic image updates did (app/image_updates.py): one row per
-- update, rollback, failure, available build or skip, newest kept. Image ids
-- decide (a rolled_back new_image is never tried again on that box); the
-- registry digests are what the page shows.
CREATE TABLE IF NOT EXISTS image_updates (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at  TEXT    NOT NULL DEFAULT (datetime('now')),
    worker_id   INTEGER NOT NULL,
    slug        TEXT    NOT NULL,
    result      TEXT    NOT NULL,
    old_image   TEXT    NOT NULL DEFAULT '',
    new_image   TEXT    NOT NULL DEFAULT '',
    old_digest  TEXT    NOT NULL DEFAULT '',
    new_digest  TEXT    NOT NULL DEFAULT '',
    detail      TEXT    NOT NULL DEFAULT ''
);

CREATE INDEX IF NOT EXISTS idx_image_updates_target
    ON image_updates (worker_id, slug, new_image);

-- Daily rewards (app/claims.py, docs/daily-rewards.md): per service, whether
-- the owner switched auto-claim on, why it is paused, when the job may try
-- next, and the provider's last status read. One row per service per install:
-- the provider account is shared, so the switch is the household's. `posts`
-- counts claim requests in the window named by `posts_window`.
-- `notify_pending` is the auto-claim event whose push has not gone out yet
-- (no target took it, or quiet hours held it): the job sends it again.
-- `login_fp` is a sha256 of the saved login's identity (the email, never a
-- password or a token) when the owner switched auto-claim on: a login for
-- another account ends that consent. `status_fp` is the same fingerprint for
-- the login the last status read used: another account's status is never
-- shown as this one's. No secret and no on-chain id is ever stored here.
CREATE TABLE IF NOT EXISTS claim_state (
    slug            TEXT    PRIMARY KEY,
    auto_enabled    INTEGER NOT NULL DEFAULT 0,
    enabled_by      INTEGER,
    enabled_at      TEXT,
    paused          TEXT,
    failures        INTEGER NOT NULL DEFAULT 0,
    posts           INTEGER NOT NULL DEFAULT 0,
    posts_window    TEXT,
    next_attempt_at TEXT,
    status_due      INTEGER,
    status_amount   REAL,
    status_currency TEXT,
    status_at       TEXT,
    hold_until      TEXT,
    notify_pending  TEXT,
    login_fp        TEXT,
    status_fp       TEXT,
    updated_at      TEXT    NOT NULL DEFAULT (datetime('now'))
);

-- What each claim did: one row per claim, open, skip and failed attempt.
-- `detail` is a short code CashPilotClub wrote (app/claim_adapters.py), never
-- a provider's answer. `actor` is users.id, NULL for the job. `login_fp` is
-- the saved login's fingerprint when the row was written (claim_state above),
-- NULL without a login: a claim made for one account never closes the window
-- of another.
CREATE TABLE IF NOT EXISTS claim_log (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    slug        TEXT    NOT NULL,
    at          TEXT    NOT NULL,
    trigger     TEXT    NOT NULL,
    result      TEXT    NOT NULL,
    amount      REAL,
    currency    TEXT,
    detail      TEXT    NOT NULL DEFAULT '',
    actor       INTEGER,
    login_fp    TEXT
);

CREATE INDEX IF NOT EXISTS idx_claim_log_slug_at ON claim_log (slug, at);
"""


def _image_updates_seed(fresh_install: bool) -> str:
    """The statement that writes an install's first image update setting, kept if the owner saved one.

    A literal, so it runs inside the same executescript as the table. The value
    is CashPilot's own default, never input, and is quoted as SQL quotes it.
    """
    from app import image_updates

    def literal(text: str) -> str:
        return "'" + text.replace("'", "''") + "'"

    value = json.dumps(image_updates.default_settings(fresh_install))
    return (
        f"\nINSERT OR IGNORE INTO config (key, value) VALUES ({literal(image_updates.CONFIG_KEY)}, {literal(value)});"
    )


# ---------------------------------------------------------------------------
# Shared connection management
# ---------------------------------------------------------------------------
#
# Each event loop gets a single long-lived aiosqlite connection. In production
# there is one uvicorn loop, so all 36 DB helpers reuse one connection instead
# of opening (and WAL-initialising) a fresh one on every call. Tests use
# ``asyncio.run(...)`` which creates a brand-new loop per call, so each test
# gets its own isolated connection.
#
# The 36 helpers keep their ``db = await _get_db(); try: ... finally:
# await db.close()`` shape unchanged. ``_get_db()`` hands back a
# ``_BorrowedConnection`` proxy whose ``.close()`` is a no-op, so the borrowed
# handle's ``finally`` never actually tears down the shared connection.

_shared_conns: dict[int, aiosqlite.Connection] = {}

#: SQLite's primary result code for "another connection holds the lock". Its
#: extended codes (SQLITE_BUSY_SNAPSHOT is 517) share the low byte.
_SQLITE_BUSY = 5
_SQLITE_BUSY_SNAPSHOT = 517

#: Shared connections (by id) whose last write failed with SQLITE_BUSY_SNAPSHOT
#: and were rolled back. A second such failure with no successful write in
#: between means the rollback did not free the snapshot.
_stale_after_rollback: set[int] = set()


def _rollback_if_busy(raw: sqlite3.Connection, run: Any, *args: Any) -> Any:
    """Run one statement on the shared connection; on SQLITE_BUSY, end the transaction it opened.

    Runs on the connection's own thread, so nothing else can slip in between
    the failure and the rollback.

    Why: the sqlite3 module opens a transaction (BEGIN) before every INSERT,
    UPDATE or DELETE. When that write waits out the busy timeout behind another
    connection, the statement fails but the BEGIN stays. The next read on the
    shared connection, from any task, then pins a snapshot inside that
    transaction, and once another connection commits (``record_usage`` does on
    every heartbeat) every later write here fails at once with
    SQLITE_BUSY_SNAPSHOT. No helper rolls back after a failed write, so it
    never ends: on 2026-10-31 this stopped every write for nine minutes,
    until a restart.

    Rolling back is safe: a connection that gets SQLITE_BUSY does not hold the
    write lock, so its transaction has no writes in it, from this task or any
    other. Only the stale snapshot is dropped.

    What a rollback cannot free: a cursor still part-way through a SELECT on
    this connection keeps its own snapshot until it is read to the end or
    freed. The helpers' cursors are locals, freed when the helper returns, so
    this only lasts while one is alive (or kept alive by a stored traceback).
    ``in_transaction`` reads False in that state, so it is told apart by the
    next write failing the same way, and the log says so.
    """
    try:
        result = run(*args)
    except sqlite3.OperationalError as exc:
        code = getattr(exc, "sqlite_errorcode", 0)
        if (code & 0xFF) != _SQLITE_BUSY:
            raise
        rolled_back = raw.in_transaction
        if rolled_back:
            raw.rollback()
        key = id(raw)
        name = getattr(exc, "sqlite_errorname", "SQLITE_BUSY")
        if code == _SQLITE_BUSY_SNAPSHOT and key in _stale_after_rollback:
            _logger.warning(
                "A write still finds the database locked (%s) after a rollback: something on the "
                "shared connection, most likely an unfinished cursor, still holds an old snapshot",
                name,
            )
        elif rolled_back:
            _logger.warning("A write found the database locked (%s); rolled back the transaction it left open", name)
        if code == _SQLITE_BUSY_SNAPSHOT and rolled_back:
            _stale_after_rollback.add(key)
        raise
    if raw.in_transaction:
        # A write got in (legacy mode only opens a transaction for one), so the
        # snapshot is current again.
        _stale_after_rollback.discard(id(raw))
    return result


class _GatedCursor(aiosqlite.Cursor):
    """A cursor on the shared connection whose statements wait for a hold.

    A task can keep a cursor from before a hold began. Without the wait, its
    next statement would land in the holder's transaction, and the holder's
    commit or rollback would take it along.
    """

    async def execute(self, sql: str, parameters: Any = None) -> _GatedCursor:
        await _wait_for_shared_hold()
        await super().execute(sql, parameters)
        return self

    async def executemany(self, sql: str, parameters: Any) -> _GatedCursor:
        await _wait_for_shared_hold()
        await super().executemany(sql, parameters)
        return self

    async def executescript(self, sql_script: str) -> _GatedCursor:
        await _wait_for_shared_hold()
        await super().executescript(sql_script)
        return self


class _BorrowedConnection:
    """A borrowed view onto a shared aiosqlite connection.

    Delegates every attribute (execute, commit, fetch*, row_factory, ...) to
    the real connection, but turns ``close()`` into an async no-op and makes
    ``async with`` a pass-through. This lets call sites keep their
    ``finally: await db.close()`` pattern byte-for-byte while the underlying
    connection stays open and shared for the lifetime of the event loop.
    """

    __slots__ = ("_conn",)

    def __init__(self, conn: aiosqlite.Connection) -> None:
        object.__setattr__(self, "_conn", conn)

    def __getattr__(self, name: str) -> Any:
        return getattr(object.__getattribute__(self, "_conn"), name)

    def __setattr__(self, name: str, value: Any) -> None:
        setattr(object.__getattribute__(self, "_conn"), name, value)

    # Decorated like aiosqlite's own, so ``async with db.execute(...)`` keeps working.
    @_awaitable_or_context
    async def execute(self, sql: str, parameters: Any = None) -> aiosqlite.Cursor:
        """``Connection.execute``, but a write refused as locked leaves no transaction open.

        See ``_rollback_if_busy``. Returns the same cursor aiosqlite would.
        """
        await _wait_for_shared_hold()
        conn = object.__getattribute__(self, "_conn")
        raw = conn._conn
        cursor = await conn._execute(_rollback_if_busy, raw, raw.execute, sql, [] if parameters is None else parameters)
        return _GatedCursor(conn, cursor)

    @_awaitable_or_context
    async def executemany(self, sql: str, parameters: Any) -> aiosqlite.Cursor:
        """``Connection.executemany`` with the same guard as ``execute``."""
        await _wait_for_shared_hold()
        conn = object.__getattribute__(self, "_conn")
        raw = conn._conn
        cursor = await conn._execute(_rollback_if_busy, raw, raw.executemany, sql, parameters)
        return _GatedCursor(conn, cursor)

    # Every other way to run SQL or end a transaction also waits for a hold,
    # so no statement of another task lands inside the holder's transaction.
    @_awaitable_or_context
    async def executescript(self, sql: str) -> aiosqlite.Cursor:
        await _wait_for_shared_hold()
        conn = object.__getattribute__(self, "_conn")
        return _GatedCursor(conn, (await conn.executescript(sql))._cursor)

    @_awaitable_or_context
    async def execute_fetchall(self, sql: str, parameters: Any = None) -> Any:
        await _wait_for_shared_hold()
        return await object.__getattribute__(self, "_conn").execute_fetchall(sql, parameters)

    @_awaitable_or_context
    async def execute_insert(self, sql: str, parameters: Any = None) -> Any:
        await _wait_for_shared_hold()
        return await object.__getattribute__(self, "_conn").execute_insert(sql, parameters)

    @_awaitable_or_context
    async def cursor(self) -> aiosqlite.Cursor:
        await _wait_for_shared_hold()
        conn = object.__getattribute__(self, "_conn")
        return _GatedCursor(conn, (await conn.cursor())._cursor)

    async def commit(self) -> None:
        await _wait_for_shared_hold()
        await object.__getattribute__(self, "_conn").commit()

    async def rollback(self) -> None:
        await _wait_for_shared_hold()
        await object.__getattribute__(self, "_conn").rollback()

    async def close(self) -> None:
        """No-op: the shared connection outlives any individual borrow."""
        return None

    async def __aenter__(self) -> _BorrowedConnection:
        return self

    async def __aexit__(self, *exc: object) -> bool:
        return False


class _TransactionConnection:
    """Handle bound by ``atomic()``: helpers share one SQLite transaction.

    Individual ``commit()`` and ``close()`` calls are no-ops; ``atomic()``
    commits once on clean exit and rolls back on any error or cancellation.
    """

    __slots__ = ("_conn",)

    def __init__(self, conn: aiosqlite.Connection) -> None:
        object.__setattr__(self, "_conn", conn)

    def __getattr__(self, name: str) -> Any:
        return getattr(object.__getattribute__(self, "_conn"), name)

    async def commit(self) -> None:
        return None

    async def close(self) -> None:
        return None

    async def __aenter__(self) -> _TransactionConnection:
        return self

    async def __aexit__(self, *exc: object) -> bool:
        return False


_active_tx: contextvars.ContextVar[_TransactionConnection | None] = contextvars.ContextVar("_active_tx", default=None)


@contextlib.asynccontextmanager
async def atomic() -> AsyncIterator[None]:
    """Run multiple database helpers in one SQLite ``BEGIN IMMEDIATE`` transaction."""
    if _active_tx.get() is not None:
        yield
        return
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as conn:
        conn.row_factory = aiosqlite.Row
        await conn.execute("PRAGMA foreign_keys=ON")
        await conn.execute("PRAGMA busy_timeout=5000")
        await conn.execute("BEGIN IMMEDIATE")
        token = _active_tx.set(_TransactionConnection(conn))
        try:
            yield
            await conn.commit()
        except BaseException:
            await conn.rollback()
            raise
        finally:
            _active_tx.reset(token)


def _open_connection() -> aiosqlite.Connection:
    """Create an unawaited aiosqlite connection with row factory + PRAGMAs.

    The returned object is the ``aiosqlite.connect(...)`` awaitable/context
    manager; the caller awaits it to obtain the live connection. The row
    factory and PRAGMAs are applied once per connection in ``_get_db()``.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    return aiosqlite.connect(str(DB_PATH))


async def _get_db() -> _BorrowedConnection:
    """Return a borrowed handle on this event loop's shared connection.

    Opens (and caches) a connection the first time it is needed on a given
    loop, or whenever the cached connection has been closed. The returned
    ``_BorrowedConnection`` is safe to ``close()`` — it is a no-op.
    """
    tx = _active_tx.get()
    if tx is not None:
        return tx  # type: ignore[return-value]
    loop = asyncio.get_running_loop()
    key = id(loop)
    conn = _shared_conns.get(key)

    needs_open = conn is None
    if conn is not None:
        try:
            needs_open = not conn._running
        except AttributeError:
            needs_open = False

    if needs_open:
        conn = await _open_connection()
        conn.row_factory = aiosqlite.Row
        # Enable incremental auto-vacuum on brand-new databases before WAL
        # writes page 1, so weekly page reclamation runs in-place without a
        # full-DB VACUUM copy (CashPilot-y2ap).
        async with conn.execute("PRAGMA page_count") as cur:
            row = await cur.fetchone()
            if row and int(row[0]) == 0:
                await conn.execute("PRAGMA auto_vacuum=INCREMENTAL")
        await conn.execute("PRAGMA journal_mode=WAL")
        await conn.execute("PRAGMA foreign_keys=ON")
        await conn.execute("PRAGMA busy_timeout=5000")
        # In WAL mode NORMAL is durable across app crashes (only a power loss can lose
        # the last transactions) and skips an fsync on every commit — a large win on the
        # write-heavy health-check path that commits per service each cycle.
        await conn.execute("PRAGMA synchronous=NORMAL")
        _shared_conns[key] = conn

    return _BorrowedConnection(conn)


async def connect_shared() -> None:
    """Eagerly open the shared connection for the current event loop."""
    await _get_db()


#: Per event loop: the task that holds the shared connection, and the event
#: set when it lets go. See _hold_shared_connection.
_shared_holds: dict[int, tuple[asyncio.Task[Any] | None, asyncio.Event]] = {}

#: How long a hold waits for a transaction another task left open on the
#: shared connection (a write between its statement and its commit).
SHARED_HOLD_WAIT = 30.0


async def _wait_for_shared_hold() -> None:
    """Wait while another task holds this loop's shared connection."""
    key = id(asyncio.get_running_loop())
    while (hold := _shared_holds.get(key)) is not None and hold[0] is not asyncio.current_task():
        await hold[1].wait()


@contextlib.asynccontextmanager
async def _hold_shared_connection(db: _BorrowedConnection) -> AsyncIterator[None]:
    """Run the body as the only task using the shared connection.

    Every statement, commit and rollback that another task sends through a
    borrowed connection waits until the body ends (_BorrowedConnection), so
    none of them lands inside a transaction the body opens. The hold starts
    only when no other task has a transaction open on the connection: that
    task finishes its commit first. Holds queue behind each other.
    """
    loop = asyncio.get_running_loop()
    key = id(loop)
    conn = object.__getattribute__(db, "_conn")
    deadline = loop.time() + SHARED_HOLD_WAIT
    while True:
        await _wait_for_shared_hold()
        released = asyncio.Event()
        _shared_holds[key] = (asyncio.current_task(), released)
        # Queued after every statement sent before the hold, so it sees the
        # transaction state they leave.
        try:
            busy = await conn._execute(lambda: conn._conn.in_transaction)
        except BaseException:
            _shared_holds.pop(key, None)
            released.set()
            raise
        if not busy:
            break
        _shared_holds.pop(key, None)
        released.set()
        if loop.time() > deadline:
            raise TimeoutError("another task keeps a transaction open on the shared database connection")
        await asyncio.sleep(0.05)
    try:
        yield
    finally:
        _shared_holds.pop(key, None)
        released.set()


#: How long ``close_shared`` waits for earnings imports still writing. The
#: lifespan closes the database after the fleet port's stop(), which may
#: already have used 8 s of Docker's 10 s stop grace, and an import that waits
#: for a write lock held elsewhere waits out its 5 s busy timeout.
CLOSE_WRITES_TIMEOUT = 1.0

#: Closes left to finish behind an import still writing (see ``close_shared``).
_late_closes: set[asyncio.Task[None]] = set()

#: How many times ``close_shared`` ran on each loop. An earnings import queued
#: behind another one writes only if it did not run meanwhile.
_shared_closes: dict[int, int] = {}


def _report_late_close(closing: asyncio.Task[None]) -> None:
    if closing.cancelled():
        return
    exc = closing.exception()
    if exc is not None:
        _logger.warning("The database closed after the shutdown went on, with an error: %r", exc)


async def close_shared() -> None:
    """Close and forget the current event loop's shared connection."""
    try:
        loop = asyncio.get_running_loop()
    except RuntimeError:
        return
    # An earnings import whose request was cancelled is still writing here.
    # aiosqlite would queue the close between its statement and its commit,
    # and the close drops the uncommitted rows. So wait for it, but only for
    # CLOSE_WRITES_TIMEOUT.
    writes = [w for w in _earnings_writes if w.get_loop() is loop]
    pending: set[asyncio.Task[None]] = set()
    if writes:
        _done, pending = await asyncio.wait(writes, timeout=CLOSE_WRITES_TIMEOUT)
    conn = _shared_conns.pop(id(loop), None)
    _shared_closes[id(loop)] = _shared_closes.get(id(loop), 0) + 1
    if not pending:
        if conn is not None:
            raw = conn._connection
            try:
                await conn.close()
            finally:
                if raw is not None:
                    _stale_after_rollback.discard(id(raw))
        return
    _logger.warning(
        "Closing the database with %d earnings import(s) still writing after %g s; what they had not "
        "committed is rolled back whole, and the boxes send it again.",
        len(pending),
        CLOSE_WRITES_TIMEOUT,
    )
    if conn is not None:
        # The imports waiting for their turn now find the database closed and
        # give up. The one writing cannot be stopped: sqlite3's interrupt does
        # not end a busy wait. The close queues behind its statement, so it is
        # not waited for here; SQLite rolls back whatever is not committed.
        raw = conn._connection
        closing = asyncio.ensure_future(conn.close())
        if raw is not None:
            key = id(raw)
            closing.add_done_callback(lambda _closing: _stale_after_rollback.discard(key))
        _late_closes.add(closing)
        closing.add_done_callback(_late_closes.discard)
        closing.add_done_callback(_report_late_close)


async def _dedupe_earnings_before_indexing(db: Any) -> None:
    """Clear the way for the unique earnings index on an old volume.

    ``_SCHEMA`` is replayed on EVERY startup, and it contains
    ``CREATE UNIQUE INDEX IF NOT EXISTS idx_earnings_platform_date``. On an
    installation whose ``/data`` predates that index and that accumulated two
    rows for the same platform and date, creating it raises IntegrityError —
    inside ``executescript``, which nothing catches, during ``lifespan`` — and
    the application does not start AT ALL. Verified: a two-duplicate-row
    database fails ``init_db`` with "UNIQUE constraint failed".

    That is the one piece of schema evolution here without a defensive
    migration; every other column change is guarded by a ``PRAGMA table_info``
    check. Recovering by hand means opening SQLite on a container that will not
    boot, which is a bad thing to ask of someone whose dashboard just died.

    Deliberately conservative: this touches nothing unless the index is genuinely
    absent AND duplicates genuinely exist, and it keeps the HIGHEST id per
    (platform, date) — the most recently written row, which is what an upsert
    would have left behind had the index been there all along.
    """
    cursor = await db.execute(
        "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_earnings_platform_source_date'"
    )
    if await cursor.fetchone():
        return  # Index already present, so duplicates cannot exist.

    cursor = await db.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'earnings'")
    if not await cursor.fetchone():
        return  # Fresh install; the table is about to be created cleanly.

    # This runs BEFORE the `source` column is added, so the key must match
    # whichever schema is actually on disk. Referencing `source` unconditionally
    # crashes init_db on exactly the volume this helper exists to rescue.
    cursor = await db.execute("PRAGMA table_info(earnings)")
    columns = {row["name"] for row in await cursor.fetchall()}
    has_source = "source" in columns
    key = "platform || '|' || COALESCE(source, 'server') || '|' || date" if has_source else "platform || '|' || date"
    group_by = "platform, source, date" if has_source else "platform, date"

    if "account_id" in columns:
        group_by += ", account_id"
        key += " || '|' || account_id"
    cursor = await db.execute(f"SELECT COUNT(*) - COUNT(DISTINCT {key}) AS extra FROM earnings")
    row = await cursor.fetchone()
    extra = int(row["extra"] or 0)
    if extra <= 0:
        return

    _logger.warning(
        "Found %d duplicate earnings row(s) predating the unique index. Keeping the most recent "
        "reading for each platform and date and removing the rest, so the index can be created "
        "and the application can start.",
        extra,
    )
    await db.execute(f"DELETE FROM earnings WHERE id NOT IN (SELECT MAX(id) FROM earnings GROUP BY {group_by})")
    await db.commit()


async def _encrypt_legacy_plaintext_credentials(db: Any) -> int:
    """Re-encrypt secret config values written before at-rest encryption existed.

    Reads are backward compatible — decrypt_value returns an unprefixed value
    as-is — which is what makes an upgrade work at all, and also what left the
    plaintext sitting there forever. Two users on identical code end up with
    different at-rest protection for the same secret, and nothing tells the
    upgraded one: a copied backup, a Duplicacy snapshot or a shared /data hands
    over the live provider password. It stays plaintext until the user happens
    to re-enter it.

    This also covers keys that only BECAME secret later. The suffix list was
    widened after an audit found the boundary was a naming convention with
    nothing enforcing it, and values written before that widening are plaintext
    under a key that is now recognised as a credential.

    Never runs under an ephemeral key. Encrypting with a key that vanishes on
    restart would turn a readable credential into a permanently unrecoverable
    one — strictly worse than the plaintext this is meant to fix.
    """
    if _fernet_key_is_ephemeral:
        _logger.warning(
            "Not re-encrypting stored credentials: the credential-encryption key is "
            "ephemeral, so anything encrypted now would be unreadable after a restart. "
            "Set CASHPILOT_ENCRYPTION_KEY or fix the data directory, then restart."
        )
        return 0

    cursor = await db.execute("SELECT key, value FROM config")
    rows = await cursor.fetchall()
    stale = [
        (r["key"], r["value"])
        for r in rows
        if r["value"] and _is_secret_key(r["key"]) and not str(r["value"]).startswith(_ENC_PREFIX)
    ]
    if not stale:
        return 0

    for key, value in stale:
        await db.execute("UPDATE config SET value = ? WHERE key = ?", (encrypt_value(str(value)), key))
    await db.commit()
    # The key NAMES are safe to log and are what an operator needs to confirm the
    # pass did what they expect. The values are exactly what must never appear.
    _logger.info(
        "Encrypted %d stored credential(s) that predated at-rest encryption: %s",
        len(stale),
        ", ".join(sorted(k for k, _ in stale)),
    )
    return len(stale)


#: What this build's schema looks like. Bumped by hand when a migration is added.
#:
#: REPORTED, NEVER USED AS A GATE. Every migration below is guarded by its own
#: ``PRAGMA table_info`` check, and that stays the source of truth. If this number
#: decided whether migrations ran, a database whose user_version said 10 but was
#: missing a column -- an interrupted upgrade, a restored backup, a hand-edited
#: file -- could never be repaired, because the gate would say there was nothing
#: to do. The guards are idempotent and cheap; the version is for the operator.
SCHEMA_VERSION = 22

#: The first version that keeps each day's payout address and low (CashPilot-ftrt).
#: An older build updates a day's balance without its low, so a database that
#: has the columns but says an older version was run by such a build since.
PAYOUT_EVIDENCE_SINCE = 21


async def init_db() -> None:
    """Create tables if they don't exist."""
    db = await _get_db()
    # What actually changed on THIS boot, for the log line at the end. An
    # operator watching `docker logs` during an upgrade could previously not
    # tell a clean start from one that had just rewritten the earnings table.
    applied: list[str] = []
    try:
        await _dedupe_earnings_before_indexing(db)
        # _SCHEMA drops the per-day usage table the hourly one replaced.
        cursor = await db.execute("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'usage_daily'")
        if await cursor.fetchone():
            applied.append("usage_daily dropped (replaced by usage_hourly)")
        cursor = await db.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
        tables_before = {row["name"] for row in await cursor.fetchall()}
        if "image_updates" in tables_before:
            await db.executescript(_SCHEMA + earning_accounts.SCHEMA)
        else:
            # The first start with image updates: a new install updates its
            # earners by itself, an upgraded one is offered it and stays off
            # until the owner says yes (app/image_updates.py). The table and
            # that setting commit together: a start cut off between them would
            # leave the table, and the next start would never write the setting,
            # or would take a new install for an upgraded one.
            try:
                await db.executescript(
                    "BEGIN;\n"
                    + _SCHEMA
                    + earning_accounts.SCHEMA
                    + _image_updates_seed(not tables_before)
                    + "\nCOMMIT;"
                )
            except BaseException:
                # The connection is shared: a transaction left open would be
                # committed by the next write, half a schema with it.
                await db.rollback()
                raise
        # _SCHEMA creates any missing table silently (CREATE TABLE IF NOT
        # EXISTS). On an existing database that is a migration (12 -> 13 added
        # state_backups), so the log line names it. A fresh file is not.
        cursor = await db.execute("SELECT name FROM sqlite_master WHERE type = 'table'")
        created = sorted({row["name"] for row in await cursor.fetchall()} - tables_before - {"sqlite_sequence"})
        if created and tables_before:
            applied.append(("table " if len(created) == 1 else "tables ") + ", ".join(created) + " created")
        # Migrate workers table: add client_id (UNIQUE) and apps columns
        cursor = await db.execute("PRAGMA table_info(workers)")
        cols = {row["name"] for row in await cursor.fetchall()}
        if "client_id" not in cols:
            applied.append("workers.client_id")
            # Rebuild table: UNIQUE moves from name → client_id, name becomes display-only.
            # Existing rows get client_id = name for backward compat.
            has_apps = "apps" in cols
            apps_select = "apps" if has_apps else "'[]'"
            _logger.info("Migrating workers table: adding client_id column")
            await db.executescript(f"""
                -- executescript COMMITS PER STATEMENT, so an interruption
                -- between CREATE and RENAME leaves workers_new behind
                -- permanently. The guard above ("client_id" not in cols) is
                -- still true on the next boot, so the rebuild re-runs, the
                -- CREATE fails with "table already exists", init_db raises, and
                -- the app never starts again. Reproduced: a leftover
                -- workers_new plus a pre-client_id workers table bricks startup
                -- on every subsequent restart.
                --
                -- Dropping any leftover first makes the rebuild re-entrant. The
                -- leftover is always disposable: it is only ever a partial copy
                -- of workers, which is still intact until the DROP below.
                DROP TABLE IF EXISTS workers_new;
                CREATE TABLE workers_new (
                    id              INTEGER PRIMARY KEY AUTOINCREMENT,
                    client_id       TEXT    NOT NULL UNIQUE,
                    name            TEXT    NOT NULL DEFAULT '',
                    url             TEXT    NOT NULL DEFAULT '',
                    status          TEXT    NOT NULL DEFAULT 'online',
                    containers      TEXT    NOT NULL DEFAULT '[]',
                    apps            TEXT    NOT NULL DEFAULT '[]',
                    system_info     TEXT    NOT NULL DEFAULT '{{}}',
                    last_heartbeat  TEXT,
                    registered_at   TEXT    NOT NULL DEFAULT (datetime('now'))
                );
                INSERT INTO workers_new
                    (id, client_id, name, url, status, containers, apps, system_info, last_heartbeat, registered_at)
                SELECT id, name, name, url, status, containers, {apps_select}, system_info, last_heartbeat, registered_at
                FROM workers;
                DROP TABLE workers;
                ALTER TABLE workers_new RENAME TO workers;
                CREATE INDEX IF NOT EXISTS idx_workers_status ON workers (status);
            """)
        elif "apps" not in cols:
            applied.append("workers.apps")
            await db.execute("ALTER TABLE workers ADD COLUMN apps TEXT NOT NULL DEFAULT '[]'")

        # Migrate workers table: add api_key_enc for per-worker fleet keys.
        # (cols is the pre-rebuild snapshot; on a fresh DB the column comes from
        # _SCHEMA so it is already present here and the ALTER is skipped.)
        if "api_key_enc" not in cols:
            applied.append("workers.api_key_enc")
            await db.execute("ALTER TABLE workers ADD COLUMN api_key_enc TEXT")
        if "key_confirmed" not in cols:
            applied.append("workers.key_confirmed")
            await db.execute("ALTER TABLE workers ADD COLUMN key_confirmed INTEGER NOT NULL DEFAULT 0")
        if "key_issued_at" not in cols:
            applied.append("workers.key_issued_at")
            # When the per-worker key was minted, so the window in which the
            # SHARED key still works for that worker can be bounded.
            await db.execute("ALTER TABLE workers ADD COLUMN key_issued_at TEXT")

            # Backfilled to NOW, not to NULL and not to the distant past.
            # Every already-enrolled-but-unconfirmed worker would otherwise be
            # instantly past its window the moment this upgrade lands, and a
            # patch release would take a working fleet offline with no warning.
            # Absent is not expired: these get a full fresh window, and only a
            # worker that still cannot confirm within it is cut off.
            await db.execute(
                "UPDATE workers SET key_issued_at = datetime('now') "
                "WHERE api_key_enc IS NOT NULL AND api_key_enc != '' AND key_confirmed = 0"
            )

        cursor = await db.execute("PRAGMA table_info(deployment_specs)")
        if "prior_spec_encrypted" not in {row["name"] for row in await cursor.fetchall()}:
            applied.append("deployment_specs.prior_spec_encrypted")
            await db.execute("ALTER TABLE deployment_specs ADD COLUMN prior_spec_encrypted TEXT")

        # A copy removal the worker has not confirmed yet. NULL is the truthful
        # backfill: no removal was pending before this column existed.
        cursor = await db.execute("PRAGMA table_info(proxied_copies)")
        copy_cols = {row["name"] for row in await cursor.fetchall()}
        if copy_cols and "removing_since" not in copy_cols:
            applied.append("proxied_copies.removing_since")
            await db.execute("ALTER TABLE proxied_copies ADD COLUMN removing_since TEXT")
        # A copy still on its original's old device name. 0 is the truthful
        # backfill: no rename existed before this column.
        if copy_cols and "rename_pending" not in copy_cols:
            applied.append("proxied_copies.rename_pending")
            await db.execute("ALTER TABLE proxied_copies ADD COLUMN rename_pending INTEGER NOT NULL DEFAULT 0")
        # '[]' is the truthful backfill: no copy could hold anything to acknowledge before.
        if copy_cols and "acknowledged" not in copy_cols:
            applied.append("proxied_copies.acknowledged")
            await db.execute("ALTER TABLE proxied_copies ADD COLUMN acknowledged TEXT NOT NULL DEFAULT '[]'")
        # NULL is the truthful backfill: unknown, so the deployment record decides.
        if copy_cols and "runs_alone" not in copy_cols:
            applied.append("proxied_copies.runs_alone")
            await db.execute("ALTER TABLE proxied_copies ADD COLUMN runs_alone INTEGER")

        # The appearance choice, per user. NULL means "never chosen".
        cursor = await db.execute("PRAGMA table_info(user_preferences)")
        pref_cols = {row["name"] for row in await cursor.fetchall()}
        if "theme" not in pref_cols:
            applied.append("user_preferences.theme")
            await db.execute("ALTER TABLE user_preferences ADD COLUMN theme TEXT")
        # The language choice, per user. NULL means "never chosen": the
        # browser's Accept-Language decides, as it did before this column.
        if "language" not in pref_cols:
            applied.append("user_preferences.language")
            await db.execute("ALTER TABLE user_preferences ADD COLUMN language TEXT")

        # Migrate earnings table: add fx_rate_usd so a non-USD balance's value at the
        # time it was recorded stays reconstructable (rates are only cached live).
        cursor = await db.execute("PRAGMA table_info(earnings)")
        earnings_cols = {row["name"] for row in await cursor.fetchall()}
        if "fx_rate_usd" not in earnings_cols:
            applied.append("earnings.fx_rate_usd")
            await db.execute("ALTER TABLE earnings ADD COLUMN fx_rate_usd REAL")
        # Add `source`: WHO took the reading. Existing rows were all taken by
        # this server's own collectors, so 'server' is the truthful backfill
        # rather than a placeholder -- there was no other sampler before this.
        if "source" not in earnings_cols:
            applied.append("earnings.source")
            await db.execute("ALTER TABLE earnings ADD COLUMN source TEXT NOT NULL DEFAULT 'server'")
        # NULL is the truthful backfill: no reading before this carried a
        # running total, so their deltas stay balance deltas (issue #488).
        if "earned" not in earnings_cols:
            applied.append("earnings.earned")
            await db.execute("ALTER TABLE earnings ADD COLUMN earned REAL")
        # NULL for both is the truthful backfill: no earlier reading recorded
        # its address or the day's low (CashPilot-ftrt).
        had_payout_evidence = {"payout_address", "daily_low"} <= set(earnings_cols)
        if "payout_address" not in earnings_cols:
            applied.append("earnings.payout_address")
            await db.execute("ALTER TABLE earnings ADD COLUMN payout_address TEXT")
        if "daily_low" not in earnings_cols:
            applied.append("earnings.daily_low")
            await db.execute("ALTER TABLE earnings ADD COLUMN daily_low REAL")
        # Unconditional, and only AFTER the column is guaranteed to exist. This
        # is the ONLY place the index is created, so a fresh install and an
        # upgraded volume take the same path -- declaring it in _SCHEMA instead
        # broke every upgrade, because `CREATE TABLE IF NOT EXISTS` is a no-op
        # there and the index then named a column the ALTER had not yet added.
        #
        # Makes (platform, source, account_id, date) the idempotency key, so re-pairing or a
        # retried import overwrites a day rather than appending a second reading
        # for it -- which would difference against itself and read as zero.
        # The LEGACY index must go FIRST. On an upgraded volume
        # idx_earnings_platform_date survives, and it still forbids two sources
        # for one (platform, date) -- so the new index would be created and the
        # old one would quietly keep rejecting exactly the writes this change
        # exists to allow. Creating the replacement is not enough; the old
        # constraint has to be removed. (CodeRabbit, PR #255.)
        await db.execute("DROP INDEX IF EXISTS idx_earnings_platform_date")
        await earning_accounts.migrate(db, earnings_cols, applied)

        # Migrate deployments table: add spec_encrypted so an existing install starts
        # remembering what it deployed. Rows written before this stay empty and fall
        # back to the catalog, exactly as they do today.
        # Migrate alerts table: add the failure-kind category (CashPilot-5bdm).
        # Migrate health_events: the worker a lifecycle action went to, so a stop
        # on one box is not undone by a start of the same service on another.
        cursor = await db.execute("PRAGMA table_info(health_events)")
        health_cols = {row["name"] for row in await cursor.fetchall()}
        # NULL backfill: an old row never knew its worker or copy, so it counts for all.
        for column in ("worker_id", "instance"):
            if column not in health_cols:
                applied.append(f"health_events.{column}")
                await db.execute(f"ALTER TABLE health_events ADD COLUMN {column} INTEGER")

        cursor = await db.execute("PRAGMA table_info(alerts)")
        alerts_cols = {row["name"] for row in await cursor.fetchall()}
        if "category" not in alerts_cols:
            applied.append("alerts.category")
            # NULL backfill is the truthful one: nothing recorded before this
            # column existed ever knew its failure kind (CashPilot-5bdm).
            await db.execute("ALTER TABLE alerts ADD COLUMN category TEXT")
        if "push_pending" not in alerts_cols:
            applied.append("alerts.push_pending")
            await db.execute("ALTER TABLE alerts ADD COLUMN push_pending INTEGER NOT NULL DEFAULT 0")
        if "refused_at" not in alerts_cols:
            applied.append("alerts.refused_at")
            await db.execute("ALTER TABLE alerts ADD COLUMN refused_at TEXT")
        if "account_evidence" not in alerts_cols:
            applied.append("alerts.account_evidence")
            await db.execute("ALTER TABLE alerts ADD COLUMN account_evidence TEXT")

        cursor = await db.execute("PRAGMA table_info(deployments)")
        deployment_cols = {row["name"] for row in await cursor.fetchall()}
        if "spec_encrypted" not in deployment_cols:
            applied.append("deployments.spec_encrypted")
            await db.execute("ALTER TABLE deployments ADD COLUMN spec_encrypted TEXT NOT NULL DEFAULT ''")
        # Migrate config table: add updated_at so credential age is knowable.
        # Existing rows are left NULL — see the note on the back-fill below.
        # (This comment used to say they receive the migration time, which is
        # exactly the behaviour that was removed; leaving it would have invited
        # someone to restore the back-fill.)
        cursor = await db.execute("PRAGMA table_info(config)")
        config_cols = {row["name"] for row in await cursor.fetchall()}
        if "updated_at" not in config_cols:
            applied.append("config.updated_at")
            await db.execute("ALTER TABLE config ADD COLUMN updated_at TEXT")
            # Deliberately NOT back-filled with datetime('now').
            #
            # Doing so stamped every credential on an upgraded volume with the
            # moment of the upgrade, so the credential-health page reported all
            # of them "fresh" — including a Bytelixir session cookie that
            # expires after two hours and had in fact expired days earlier. An
            # unknown age was rendered as the most favourable known age.
            #
            # NULL is the honest value, and both consumers already handle it:
            # get_config_updated_at filters WHERE updated_at IS NOT NULL, and
            # the health endpoint skips unstamped keys.

        # 1 is the truthful backfill: a hold written before this column ended
        # with the first answer, as if one deploy shared it (issue #759).
        cursor = await db.execute("PRAGMA table_info(device_identities)")
        identity_cols = {row["name"] for row in await cursor.fetchall()}
        if identity_cols and "holders" not in identity_cols:
            applied.append("device_identities.holders")
            await db.execute("ALTER TABLE device_identities ADD COLUMN holders INTEGER NOT NULL DEFAULT 1")

        # claim_state (daily rewards) shipped before the auto-claim job's
        # pending push. NULL is the truthful backfill: nothing waits to go out.
        cursor = await db.execute("PRAGMA table_info(claim_state)")
        claim_state_cols = {row["name"] for row in await cursor.fetchall()}
        if claim_state_cols and "notify_pending" not in claim_state_cols:
            applied.append("claim_state.notify_pending")
            await db.execute("ALTER TABLE claim_state ADD COLUMN notify_pending TEXT")
        # ...and before the login fingerprint. NULL is the truthful backfill:
        # nobody knows which login a switch already on was given for, so it
        # reads as another account and that consent ends
        # (app/routers/claims.py, _login_changed).
        if claim_state_cols and "login_fp" not in claim_state_cols:
            applied.append("claim_state.login_fp")
            await db.execute("ALTER TABLE claim_state ADD COLUMN login_fp TEXT")
        # ...and before the status read's login. NULL reads as another
        # account's status: the next read replaces it.
        if claim_state_cols and "status_fp" not in claim_state_cols:
            applied.append("claim_state.status_fp")
            await db.execute("ALTER TABLE claim_state ADD COLUMN status_fp TEXT")
        # claim_log rows from before the login fingerprint keep NULL: no
        # account is known for them, so they count for whichever is saved.
        cursor = await db.execute("PRAGMA table_info(claim_log)")
        claim_log_cols = {row["name"] for row in await cursor.fetchall()}
        if claim_log_cols and "login_fp" not in claim_log_cols:
            applied.append("claim_log.login_fp")
            await db.execute("ALTER TABLE claim_log ADD COLUMN login_fp TEXT")

        # Migrate users table: add password_changed_at for session invalidation
        cursor = await db.execute("PRAGMA table_info(users)")
        user_cols = {row["name"] for row in await cursor.fetchall()}
        if "password_changed_at" not in user_cols:
            applied.append("users.password_changed_at")
            await db.execute("ALTER TABLE users ADD COLUMN password_changed_at REAL DEFAULT 0")

        # The version the database CLAIMED before this boot. 0 on anything
        # written before this was introduced, including a fully up-to-date one --
        # so the first upgrade reports "was 0" and that is honest rather than
        # alarming.
        cursor = await db.execute("PRAGMA user_version")
        row = await cursor.fetchone()
        previous = int(row[0]) if row else 0
        if had_payout_evidence and 0 < previous < PAYOUT_EVIDENCE_SINCE:
            # An older build ran on this database after a newer one: the lows
            # and addresses it left are not to be trusted. Unknown again, and a
            # week of new readings rebuilds them. 0 is a database no build has
            # stamped yet (a fresh one): nothing ran on it, nothing to forget.
            await db.execute(
                "UPDATE earnings SET payout_address = NULL, daily_low = NULL "
                "WHERE payout_address IS NOT NULL OR daily_low IS NOT NULL"
            )
            applied.append("earnings payout evidence reset after an older build")
        if previous != SCHEMA_VERSION:
            # A literal: PRAGMA does not accept a bound parameter here. Safe
            # because the value is this module's own int constant.
            await db.execute(f"PRAGMA user_version = {int(SCHEMA_VERSION)}")

        if applied:
            _logger.info(
                "Schema now at version %d (was %d). Migrations applied this boot: %s",
                SCHEMA_VERSION,
                previous,
                ", ".join(applied),
            )
        else:
            _logger.info("Schema at version %d; no migration needed this boot.", SCHEMA_VERSION)

        await db.commit()

        # After the schema is settled, so the config table certainly exists.
        await _encrypt_legacy_plaintext_credentials(db)
    finally:
        await db.close()


# --- Earnings ---


class PayoutAccount(NamedTuple):
    key: str
    value: str
    updated_at: str | None


async def payout_account(key: str) -> PayoutAccount | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT value, updated_at FROM config WHERE key = ?", (key,))
        row = await cursor.fetchone()
        return PayoutAccount(key, row["value"], row["updated_at"]) if row else None
    finally:
        await db.close()


async def collector_account(platform: str, setting: str, expected: str) -> str | None:
    """Resolve a random id for the current configuration, never derived from its value."""
    db = await _get_db()
    try:
        row = await (await db.execute("SELECT value FROM config WHERE key=?", (setting,))).fetchone()
        stored = row["value"] if row else ""
        if (decrypt_value(stored) if _is_secret_key(setting) else stored) != expected:
            return None
        await db.execute(
            """INSERT INTO collector_accounts(platform,account_id,setting)
               SELECT ?,?,? WHERE COALESCE((SELECT value FROM config WHERE key=?),'')=?
               ON CONFLICT(platform) DO NOTHING""",
            (platform, str(uuid.uuid4()), setting, setting, stored),
        )
        await db.commit()
        row = await (
            await db.execute(
                "SELECT account_id FROM collector_accounts WHERE platform=? AND setting=?",
                (platform, setting),
            )
        ).fetchone()
        return row["account_id"] if row else None
    finally:
        await db.close()


async def upsert_earnings(
    platform: str,
    balance: float,
    currency: str = "USD",
    date: str | None = None,
    fx_rate_usd: float | None = None,
    source: str = "server",
    earned: float | None = None,
    payout_address: str | None = None,
    *,
    account_id: str | None = None,
    collector: bool = False,
    account: PayoutAccount | None = None,
) -> bool:
    """Insert or update an earnings record for a platform + source + date.

    ``payout_address`` is the address the balance was read for, when the
    collector reads it by that address; None otherwise. A day that saw two
    addresses keeps '' instead, so it binds to neither. ``daily_low`` keeps the
    day's lowest reading, so a dip between two readings is not lost.

    ``earned`` is the running total of a provider read node by node (see the
    column in the schema); None for every other provider.

    ``fx_rate_usd`` is the currency -> USD rate at collection time. It is stored
    alongside the balance because exchange rates are only cached live: without it,
    the USD value of a historical non-USD reading cannot be reconstructed later.

    ``source`` is WHO took the reading: ``"server"`` for this server's own
    collectors, or a paired client's worker id. It is part of the key, so two
    machines may report the same platform on the same day -- the normal case once
    a client pushes its history -- while one machine reporting a platform twice
    for a day still upserts. Without this parameter the schema would accept a
    source but nothing could ever write one, so a client's series could not exist.

    An account-scoped collector supplies the settings snapshot used for the
    read. False means that the account changed before the write. An
    unchanged sample for the active account is still a successful read.
    """
    date = date or datetime.now(UTC).strftime("%Y-%m-%d")
    db = await _get_db()
    try:
        # Insert a new reading, or update the existing platform+date row only
        # when the balance changed (we always want the latest reading). The
        # WHERE guard preserves created_at when the balance is unchanged.
        matches = """(? IS NULL OR EXISTS (
                SELECT 1 FROM config WHERE key = ? AND value = ? AND updated_at IS ?
            )) AND (NOT ? OR EXISTS (
                SELECT 1 FROM collector_accounts WHERE platform=? AND account_id=?
            ))"""
        guard = (account.key if account else None, *(account or (None, None, None)), collector, platform, account_id)
        cursor = await db.execute(
            f"""
            INSERT INTO earnings
                (platform, balance, currency, date, fx_rate_usd, source, account_id, earned, payout_address, daily_low, created_at)
            SELECT ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                CASE WHEN ? IS NULL THEN datetime('now') ELSE strftime('%Y-%m-%d %H:%M:%f', 'now') END
            WHERE {matches}
            ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
                balance = excluded.balance,
                currency = excluded.currency,
                earned = excluded.earned,
                -- A day read for two addresses, or in two units, belongs to
                -- no address: its low may be in another unit than its balance.
                payout_address = CASE
                    WHEN earnings.payout_address IS excluded.payout_address
                     AND earnings.currency IS excluded.currency THEN earnings.payout_address
                    ELSE '' END,
                -- A row from before this column has an unknown low for the
                -- day, and it stays unknown: the earlier readings are gone.
                -- A drop during the day makes it unknown too: the balance only
                -- grows until money leaves, so the day can no longer show that
                -- nothing left (CashPilot-ftrt).
                daily_low = CASE
                    WHEN earnings.daily_low IS NULL THEN NULL
                    WHEN excluded.balance < earnings.balance THEN NULL
                    ELSE MIN(earnings.daily_low, excluded.balance) END,
                -- COALESCE, not a plain assignment: if the rate lookup failed this
                -- cycle (provider outage after a restart cleared the cache) the new
                -- value is NULL, and overwriting a known-good rate with it would
                -- destroy the very data this column exists to preserve.
                -- Only for the same unit: a rate for another coin would price
                -- this balance wrongly, and no rate is the honest answer.
                fx_rate_usd = CASE
                    WHEN earnings.currency IS excluded.currency
                    THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd)
                    ELSE excluded.fx_rate_usd END,
                created_at = excluded.created_at
            -- The balance guard preserves created_at when nothing changed, but it also
            -- meant a row already stored with a NULL rate (written pre-upgrade, or when
            -- the rate was briefly unavailable) could never be back-filled: for a
            -- service whose balance moves once a day, every later run in that day was
            -- skipped entirely. Allow the update through in that one case.
            WHERE earnings.balance != excluded.balance
               OR earnings.fx_rate_usd IS NULL
               -- A settlement can leave the balance where it was while the
               -- running total moved, and the first reading of the day after
               -- an upgrade must gain its running total.
               OR earnings.earned IS NOT excluded.earned
               -- The same balance read for another address, or in another
               -- unit, still unbinds the day.
               OR (earnings.payout_address IS NOT excluded.payout_address AND earnings.payout_address IS NOT '')
               OR earnings.currency IS NOT excluded.currency
               -- Observe an unchanged balance after an account switch as well.
               OR (? IS NOT NULL AND earnings.created_at <= (
                   SELECT updated_at FROM config WHERE key = ?
               ))
            """,
            (
                platform,
                balance,
                currency,
                date,
                fx_rate_usd,
                source,
                account_id or "",
                earned,
                payout_address,
                balance,
                account.key if account else None,
                *guard,
                account.key if account else None,
                account.key if account else None,
            ),
        )
        accepted = True
        if cursor.rowcount == 0 and (account or collector):
            # SQLite reports zero both for a stale guard and a same-day
            # no-op. Check the same guard before releasing the write lock.
            check = await db.execute(f"SELECT {matches}", guard)
            accepted = bool((await check.fetchone())[0])
        await db.commit()
        return accepted
    finally:
        await db.close()


#: Earnings imports still writing. The event loop keeps only a weak reference
#: to a task, and a request cancelled while waiting no longer holds one, so
#: this does; ``close_shared`` also waits for them before it closes.
_earnings_writes: set[asyncio.Task[None]] = set()


async def _write_earnings(rows: list[tuple[Any, ...]], earlier: Collection[asyncio.Task[None]], closes: int) -> None:
    """The write of :func:`upsert_earnings_many`: one statement, one commit.

    It runs after the imports ``earlier`` on this loop. Queued together on the
    connection's thread, each import's statement could wait out the busy
    timeout in turn, and the close would wait behind all of them. One at a
    time, an import still waiting when ``close_shared`` gives up on it finds
    that ``close_shared`` ran since ``closes`` was read, and writes nothing.
    It must not open a new shared connection: nothing would close it, and its
    thread would keep the process from exiting.
    """
    if earlier:
        await asyncio.wait(earlier)
        if _shared_closes.get(id(asyncio.get_running_loop()), 0) != closes:
            raise sqlite3.OperationalError("the database closed before this earnings import could write")
    db = await _get_db()
    try:
        try:
            await db.executemany(
                """
                INSERT INTO earnings (platform, balance, currency, date, fx_rate_usd, source, account_id)
                VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(platform, source, account_id, date) DO UPDATE SET
                    balance = excluded.balance,
                    currency = excluded.currency,
                    -- The kept rate must be for the same unit (see upsert_earnings).
                    fx_rate_usd = CASE
                        WHEN earnings.currency IS excluded.currency
                        THEN COALESCE(excluded.fx_rate_usd, earnings.fx_rate_usd)
                        ELSE excluded.fx_rate_usd END,
                    -- An imported balance carries no address and no low, so a
                    -- day it overwrites no longer proves anything about either.
                    payout_address = CASE WHEN earnings.payout_address IS NULL THEN NULL ELSE '' END,
                    daily_low = NULL,
                    created_at = datetime('now')
                WHERE earnings.balance != excluded.balance
                   OR earnings.fx_rate_usd IS NULL
                   OR earnings.currency IS NOT excluded.currency
                """,
                rows,
            )
            await db.commit()
        except Exception:
            # ROLL BACK, do not merely propagate. The connection is SHARED and
            # outlives the request, so an abandoned transaction keeps SQLite's
            # write lock and every later write on this loop -- including this
            # server's own collector -- blocks until it times out. Measured: the
            # next write took twelve seconds before this was added.
            with contextlib.suppress(Exception):
                await db.rollback()
            raise
    finally:
        await db.close()


def _report_abandoned_earnings_write(write: asyncio.Task[None]) -> None:
    """Log the failure of an import write whose request was cancelled."""
    if write.cancelled():
        return
    exc = write.exception()
    if exc is not None:
        _logger.warning("An earnings import whose request was cancelled failed; none of it was saved: %r", exc)


async def upsert_earnings_many(readings: Sequence[Mapping[str, Any]]) -> int:
    """Upsert many readings in ONE transaction. Returns how many were written.

    Same statement and same conflict rules as :func:`upsert_earnings` — this is
    purely about how often the work is committed.

    WHY IT EXISTS
    -------------
    A client importing its pre-pairing history sends up to a thousand readings
    per request, and calling ``upsert_earnings`` in a loop commits once per row.
    Every commit is an fsync, and every one of them takes SQLite's write lock —
    so a single import serialised a thousand disk syncs against the server's own
    collector, and request latency tracked disk sync cost rather than row count.

    (The connection is NOT the problem, despite appearances: ``_get_db`` hands
    out a borrowed handle on a shared per-loop connection whose ``close()`` is a
    documented no-op, so the loop was never opening and closing a thousand
    connections. It was committing a thousand times.)

    ONE TRANSACTION ALSO MEANS ALL-OR-NOTHING, which is the behaviour to want
    here: a failure part-way through leaves the caller's history exactly as it
    was rather than half-applied, and the import is idempotent so retrying costs
    a round trip.
    """
    rows = [
        (
            r["platform"],
            float(r["balance"]),
            (r.get("currency") or "USD"),
            r.get("date") or datetime.now(UTC).strftime("%Y-%m-%d"),
            r.get("fx_rate_usd"),
            (r.get("source") or "server"),
            r.get("account_id") or "",
        )
        for r in readings
    ]
    if not rows:
        # No statement, no commit. An empty import is a normal case, and taking
        # the write lock to do nothing would still block the collector.
        return 0

    # The write runs as its own task, and this request only waits for it. A
    # cancelled request (the fleet port's drain, uvicorn's shutdown) used to
    # stop waiting part-way: the executemany() still ran on the connection's
    # thread, the commit was never queued, and the import sat uncommitted on
    # the SHARED connection, holding the write lock until some other task's
    # commit saved it. Rolling it back instead could undo another task's write
    # still uncommitted there. So the write is never interrupted: it commits
    # (or fails and rolls back) as if the request were still waiting. The
    # import is idempotent, and a box that got no answer sends it again.
    loop = asyncio.get_running_loop()
    earlier = [w for w in _earnings_writes if w.get_loop() is loop]
    write = asyncio.create_task(_write_earnings(rows, earlier, _shared_closes.get(id(loop), 0)))
    _earnings_writes.add(write)
    write.add_done_callback(_earnings_writes.discard)
    try:
        await asyncio.shield(write)
    except asyncio.CancelledError:
        # Nobody awaits the write now, so its failure is reported here.
        write.add_done_callback(_report_abandoned_earnings_write)
        raise
    return len(rows)


_DAILY_BALANCES = earning_accounts.readings(balances=True)
_CURRENT = earning_accounts.readings(balances=True, current=True)
_LATEST_BALANCES = f"""
    SELECT platform, SUM(balance) AS balance, currency, MAX(date) AS date,
           SUM(CASE WHEN fx_rate_usd>0 THEN balance*fx_rate_usd END) AS priced_usd,
           CASE WHEN COUNT(fx_rate_usd)=COUNT(*) AND MIN(fx_rate_usd)>0 THEN
             COALESCE(SUM(balance*fx_rate_usd)/NULLIF(SUM(balance),0),MAX(fx_rate_usd)) END AS fx_rate_usd
    FROM ({_CURRENT}) GROUP BY platform, currency
"""
_ACCRUAL = earning_accounts.readings()


async def get_earnings_summary() -> list[dict[str, Any]]:
    """Return the latest balance for each platform."""
    db = await _get_db()
    try:
        cursor = await db.execute(_LATEST_BALANCES + " ORDER BY platform")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def get_earnings_history(period: str = "week", *, limit: int | None = 50000) -> list[dict[str, Any]]:
    """Return earnings history filtered by period (week, month, year, all).

    ``limit`` None reads every day (the retention check compares them all).
    """
    days_map = {"week": 7, "month": 30, "year": 365}
    days = days_map.get(period)

    db = await _get_db()
    try:
        query = f"SELECT platform, SUM(balance) AS balance, currency, date FROM ({_DAILY_BALANCES})"
        if days:
            query += " WHERE date >= date('now', ?)"
        query += " GROUP BY platform, currency, date ORDER BY date DESC, platform"
        if limit is not None:
            query += f" LIMIT {int(limit)}"
        cursor = await db.execute(query, (f"-{days} days",) if days else ())
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


def _usd_rate(currency: str, raw: Any) -> float | None:
    """The USD price of one unit, or None when the reading cannot be priced.

    USD is parity BY DEFINITION — trusting a stored rate on a USD row would let
    a bad rate rewrite money the collector reported exactly. For anything else
    only a finite positive number is a price:

    * ``0`` reports the platform as having earned nothing, which is
      indistinguishable from a genuinely flat balance;
    * a negative defeats the payout clamp, which applies to the delta while the
      sign is applied after it, so the total comes out NEGATIVE;
    * ``inf``/``nan`` poison the total outright.

    Anything rejected here is treated as unpriced — excluded and reported —
    rather than believed.
    """
    if currency == "USD":
        return 1.0
    if raw is None:
        return None
    value = float(raw)
    return value if math.isfinite(value) and value > 0 else None


# What each "left out of the totals" warning last said, per call site. The
# totals are recomputed on every page load and API call, so warning each time
# repeated one fact thousands of times a day; it now speaks when the set of
# affected platforms changes, and once more when the gap closes.
_unpriced_logged: dict[str, frozenset[str]] = {}


def _report_unpriced(site: str, platforms: set[str], what: str) -> None:
    """Log a pricing gap in ``what`` once per change in which platforms it hits."""
    now = frozenset(platforms)
    before = _unpriced_logged.get(site, frozenset())
    if now == before:
        return
    _unpriced_logged[site] = now
    if now:
        _logger.warning(
            "Earnings readings from %s have no usable USD rate and are left out of %s, "
            "which are therefore understated.",
            ", ".join(sorted(now)),
            what,
        )
    else:
        _logger.info("Every earnings reading in %s is priced again.", what)


def _is_a_pricing_gap(currency: str) -> bool:
    """Whether an unpriced reading in ``currency`` is missing money.

    Points (UNPRICED_BY_DESIGN) are excluded from the totals exactly like any
    unpriced reading, but they were never money, so leaving them out
    understates nothing.
    """
    return currency not in UNPRICED_BY_DESIGN


def _earned_step(before: tuple[str, float, float | None], balance: float, earned: float | None) -> float:
    """What a series earned between two consecutive readings, before clamping.

    The running total when both readings carry one (issue #488): a Mysterium
    node's balance drops each time it settles, and differencing the balance
    would clamp that day to zero although the node earned all of it. Rows
    without one, and the first reading that has one, use the balance.
    """
    if before[2] is not None and earned is not None:
        return earned - before[2]
    return balance - before[1]


@dataclass(frozen=True)
class EarnedStep:
    platform: str
    source: str
    since: str
    date: str
    currency: str
    amount: float
    rate: float | None


class _EarnedSteps:
    """Take native deltas between consecutive readings of each source."""

    def __init__(self, *, priced_only: bool = True) -> None:
        self.priced_only = priced_only
        self.unpriced: set[str] = set()
        self.previous: dict[tuple[str, str], tuple[str, float, float | None, str]] = {}
        # Only split dates need a snapshot. Keep streaming exports bounded
        # by the number of rules, even with years of daily readings.
        self.pending: dict[tuple[str, str], list[str]] = {}
        self.opening: dict[tuple[str, str, str], tuple[str, float, float | None, str] | None] = {}
        self.seen: set[tuple[str, str]] = set()

    def feed(self, row: aiosqlite.Row) -> EarnedStep | None:
        platform = row["platform"]
        source = row["series"]
        series = (platform, source)
        day = row["date"]
        before = self.previous.get(series)
        if row["split_dates"]:
            if series not in self.pending:
                self.pending[series] = sorted(json.loads(row["split_dates"]), reverse=True)
            pending = self.pending[series]
            # Freeze the last winner *before* the continuing group advances.
            # This includes a missing baseline after an unpriced observation.
            while pending and pending[-1] <= day:
                self.opening[platform, source, pending.pop()] = before
        if series not in self.seen and row["boundary"] and row["boundary"] > "0001-01-01":
            prior = row["prior_series"]
            before = self.opening.get((platform, prior, row["boundary"]), self.previous.get((platform, prior)))
        self.seen.add(series)
        currency = (row["currency"] or "USD").upper()
        rate = _usd_rate(currency, row["fx_rate_usd"])
        if rate is None:
            if _is_a_pricing_gap(currency):
                self.unpriced.add(platform)
            if self.priced_only:
                self.previous.pop(series, None)
                return None

        balance = float(row["balance"] or 0.0)
        earned = row["earned"]
        # During a gap in server coverage count the fallback's balance
        # gain now. Carry it forward against the cumulative counter so
        # resuming after a settlement neither loses nor repeats the gain.
        counter = earned
        if before and before[0] == currency and earned is None and before[2] is not None and row["mapped"]:
            counter = before[2] + max(0.0, balance - before[1])
        self.previous[series] = (currency, balance, counter, day)
        if before is None or before[0] != currency:
            return None

        # Clamp per source so a payout drop cannot cancel another source's gain.
        amount = max(0.0, _earned_step(before[:3], balance, earned))
        return EarnedStep(platform, source, before[3], day, currency, amount, rate)


async def _usd_earned_per_date(db: Any) -> tuple[dict[str, float], set[str]]:
    """USD earned per calendar date, summed across platforms.

    ONE implementation behind both the dashboard cards and the trend chart.
    They previously carried separate copies of the arithmetic and both filtered
    ``currency = 'USD'``, so an installation earning MYST, GRASS or ANYONE saw
    "$0.00 today", "$0.00 this month" and a flat-zero chart while its balances
    climbed — verified against a MystNodes-only fixture, which reported 0.00
    where the correct figure was 0.20.

    Same rules as :func:`get_earned_by_platform`, and deliberately so:

    * the delta is taken in the NATIVE currency and only then priced, because a
      balance is a running total and converting before subtracting puts the
      movement of the exchange rate inside the earnings figure;
    * a platform with no predecessor reading contributes nothing, rather than
      counting its whole opening balance as one day's earnings;
    * a reading that cannot be priced drops the baseline instead of anchoring
      the next delta, so an unpriced stretch is not silently counted whole.
    """
    cursor = await db.execute(_ACCRUAL + " ORDER BY date, platform, series")
    per_date: dict[str, float] = {}
    steps = _EarnedSteps()
    for row in await cursor.fetchall():
        step = steps.feed(row)
        if step is not None and step.rate is not None:
            per_date[step.date] = per_date.get(step.date, 0.0) + step.amount * step.rate
    return per_date, steps.unpriced


async def iter_earned_steps(end: str | None = None) -> AsyncIterator[EarnedStep]:
    """Read native earning steps in date order on a connection reserved for the export."""
    query = f"SELECT * FROM ({_ACCRUAL})"
    params = ()
    if end is not None:
        query += " WHERE date <= ?"
        params = (end,)
    query += " ORDER BY date, platform, series"
    # Earlier readings supply the opening baseline. The live collector can
    # commit on the shared connection while this cursor streams its snapshot.
    steps = _EarnedSteps(priced_only=False)
    async with aiosqlite.connect(f"{DB_PATH.resolve().as_uri()}?mode=ro", uri=True) as db:
        db.row_factory = aiosqlite.Row
        async with db.execute(query, params) as cursor:
            async for row in cursor:
                step = steps.feed(row)
                if step is not None and step.amount > 0 and step.currency not in UNPRICED_BY_DESIGN:
                    yield step


async def get_earnings_dashboard_summary() -> dict[str, Any]:
    """Return aggregated earnings stats for the dashboard."""
    db = await _get_db()
    try:
        today = datetime.now(UTC).strftime("%Y-%m-%d")
        yesterday = (datetime.now(UTC) - timedelta(days=1)).strftime("%Y-%m-%d")
        first_of_month = datetime.now(UTC).replace(day=1).strftime("%Y-%m-%d")

        # Filter after choosing the latest reading. The API converts non-USD
        # balances separately, even if the platform used to report in USD.
        cursor = await db.execute(
            f"SELECT COALESCE(SUM(balance), 0) AS total FROM ({_LATEST_BALANCES}) WHERE currency = 'USD'"
        )
        row = await cursor.fetchone()
        total = row["total"]

        # Today, this month and yesterday all come from one priced series.
        # They used to be three separate SQL aggregates that each filtered
        # currency = 'USD', so every non-USD platform was missing from all
        # three at once and the cards read $0.00 while balances climbed.
        per_date, unpriced = await _usd_earned_per_date(db)
        _report_unpriced("dashboard", unpriced, "the dashboard totals")

        today_earned = per_date.get(today, 0.0)
        # The month is the sum of clamped daily deltas rather than one delta
        # from the first of the month, so a mid-month payout counts as zero on
        # its own day instead of erasing the whole month's earnings.
        month_earned = sum(earned for day, earned in per_date.items() if day >= first_of_month)

        yesterday_earned = per_date.get(yesterday, 0.0)

        today_change = 0.0
        if yesterday_earned > 0:
            today_change = ((today_earned - yesterday_earned) / yesterday_earned) * 100

        return {
            "total": round(total, 2),
            "today": round(today_earned, 2),
            "month": round(month_earned, 2),
            "today_change": round(today_change, 1),
            # None, not 0.0. This was a literal that nothing computed, and the
            # dashboard rendered it as "+0.0%" in the positive style forever —
            # a month-over-month figure that had never been measured, presented
            # with the same confidence as one that had.
            "month_change": None,
        }
    finally:
        await db.close()


async def get_earnings_per_service() -> list[dict[str, Any]]:
    """Return per-platform earnings breakdown: latest balance, previous balance, trend."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"""
            WITH daily AS MATERIALIZED ({_DAILY_BALANCES}), current_rows AS ({_CURRENT})
            SELECT e.platform, SUM(e.balance) AS balance, MAX(e.balance) AS largest_balance, e.currency, MAX(e.date) AS date,
                   SUM(CASE WHEN h.currency=e.currency THEN h.balance ELSE 0 END) AS prev_balance,
                   SUM(CASE WHEN h.currency=e.currency THEN e.balance-h.balance ELSE 0 END) AS delta
            FROM current_rows e LEFT JOIN earnings h ON h.id=COALESCE(
              (SELECT d.id FROM daily d WHERE d.platform=e.platform AND d.series=e.series
                 AND d.date<e.date ORDER BY d.date DESC LIMIT 1),
              CASE WHEN e.boundary>'0001-01-01' AND e.date>=e.boundary THEN
                (SELECT d.id FROM daily d WHERE d.platform=e.platform AND d.series=e.prior_series
                   AND d.date<e.boundary ORDER BY d.date DESC LIMIT 1) END)
            GROUP BY e.platform,e.currency ORDER BY balance DESC
            """
        )
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def get_daily_earnings(days: int = 7) -> list[dict[str, Any]]:
    """Return daily aggregated earnings for charting (delta per day)."""
    db = await _get_db()
    try:
        # Shares the priced series with the dashboard cards, so the chart and
        # the "Today" card can no longer disagree. The previous version built
        # its own per-date balance map filtered to currency = 'USD', which drew
        # a flat-zero line for a fleet earning MYST, GRASS or ANYONE.
        #
        # It also treated a platform's FIRST-EVER reading as a delta against
        # zero, so a newly added service drew a spike the size of its whole
        # opening balance. The shared helper requires a predecessor.
        per_date, unpriced = await _usd_earned_per_date(db)
        _report_unpriced("chart", unpriced, "the daily chart figures")

        now = datetime.now(UTC)
        result = []
        for i in range(days - 1, -1, -1):
            d = now - timedelta(days=i)
            result.append(
                {
                    "date": d.strftime("%b %d"),
                    "amount": round(per_date.get(d.strftime("%Y-%m-%d"), 0.0), 2),
                }
            )

        return result
    finally:
        await db.close()


# --- Image updates (app/image_updates.py) ---

#: Rows kept in image_updates; older ones go on each write. A rolled_back or
#: restore_failed row is never dropped: it holds a failed build back on that box for good.
IMAGE_UPDATE_ROWS = 1000


async def record_image_update(
    worker_id: int,
    slug: str,
    result: str,
    *,
    old_image: str = "",
    new_image: str = "",
    old_digest: str = "",
    new_digest: str = "",
    detail: str = "",
) -> None:
    # One transaction: a prune that fails takes the insert back with it, so a
    # caller that writes the row again later cannot leave two of it. Own
    # connection: on the shared one, a write cancelled after its BEGIN ran left
    # the transaction open, and every later write on that connection failed.
    # Closing this one ends a transaction a cancel left open.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            await db.execute(
                "INSERT INTO image_updates (worker_id, slug, result, old_image, new_image, old_digest, new_digest, detail)"
                " VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                (worker_id, slug, result, old_image, new_image, old_digest, new_digest, detail[:1000]),
            )
            # The newest row of each service stays too: the bell shows it, and
            # without it an older restore failure would read as the latest result.
            await db.execute(
                "DELETE FROM image_updates WHERE result NOT IN ('rolled_back', 'restore_failed')"
                " AND id <= (SELECT MAX(id) FROM image_updates) - ?"
                " AND id NOT IN (SELECT MAX(id) FROM image_updates GROUP BY worker_id, slug)",
                (IMAGE_UPDATE_ROWS,),
            )
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def image_update_seen(worker_id: int, slug: str, new_image: str, results: tuple[str, ...]) -> bool:
    """Whether a row with one of ``results`` already names ``new_image`` for this service on this box."""
    marks = ", ".join("?" for _ in results)
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"SELECT 1 FROM image_updates WHERE worker_id = ? AND slug = ? AND new_image = ? AND result IN ({marks})"
            " LIMIT 1",
            (worker_id, slug, new_image, *results),
        )
        return await cursor.fetchone() is not None
    finally:
        await db.close()


async def newest_image_update(worker_id: int, slug: str) -> dict[str, Any] | None:
    """The newest row of one service on one box, or None."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT * FROM image_updates WHERE worker_id = ? AND slug = ? ORDER BY id DESC LIMIT 1", (worker_id, slug)
        )
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def list_newest_image_updates() -> list[dict[str, Any]]:
    """The newest row of each service on each box, newest first, however old: what the bell shows."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT * FROM image_updates WHERE id IN (SELECT MAX(id) FROM image_updates GROUP BY worker_id, slug)"
            " ORDER BY id DESC"
        )
        return [dict(row) for row in await cursor.fetchall()]
    finally:
        await db.close()


async def list_image_updates(limit: int = 200) -> list[dict[str, Any]]:
    """The newest rows first."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM image_updates ORDER BY id DESC LIMIT ?", (limit,))
        return [dict(row) for row in await cursor.fetchall()]
    finally:
        await db.close()


# --- Config ---

TARIFF_PRICE_KEYS = ("power_price_per_kwh", "electricity_price_per_kwh")
TARIFF_CONFIG_KEYS = (*TARIFF_PRICE_KEYS, "power_currency")


#: How long the stamp of a collection attempt waits for a write lock that no
#: hold of the shared connection explains. A purge's hold is waited out
#: instead: it ends within PURGE_BUDGET_S (record_collection_attempt).
COLLECTION_STAMP_BUSY_TIMEOUT = 10.0


async def record_collection_attempt(succeeded: bool) -> None:
    """Persist the bell's last check without leaving a transaction on cancellation.

    Writes on a connection of its own, so it waits for a hold of the shared
    connection first, as every statement on that connection does. A purge
    that takes the lock while the stamp waits for it ends within its budget,
    so a locked write is tried again once that hold ends.
    """
    while True:
        await _wait_for_shared_hold()
        try:
            async with aiosqlite.connect(
                str(DB_PATH), timeout=COLLECTION_STAMP_BUSY_TIMEOUT, isolation_level=None
            ) as db:
                await db.execute(
                    "INSERT OR REPLACE INTO collection_status (id, succeeded) VALUES (1, ?)",
                    (succeeded,),
                )
            return
        except sqlite3.OperationalError as exc:
            held = _shared_holds.get(id(asyncio.get_running_loop())) is not None
            if (getattr(exc, "sqlite_errorcode", 0) & 0xFF) != _SQLITE_BUSY or not held:
                raise


async def last_collection_attempt() -> bool | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT succeeded FROM collection_status WHERE id = 1")
        row = await cursor.fetchone()
        return bool(row["succeeded"]) if row is not None else None
    finally:
        await db.close()


async def get_config(key: str | None = None) -> dict[str, str] | str | None:
    """Get a single config value (if key given) or all config as a dict.

    Secret values are decrypted transparently.
    """
    db = await _get_db()
    try:
        if key:
            cursor = await db.execute("SELECT value FROM config WHERE key = ?", (key,))
            row = await cursor.fetchone()
            if not row:
                return None
            val = row["value"]
            return decrypt_value(val) if _is_secret_key(key) else val
        cursor = await db.execute("SELECT key, value FROM config")
        rows = await cursor.fetchall()
        out = _ConfigDict()
        unreadable: set[str] = set()
        for r in rows:
            k = r["key"]
            v = r["value"]
            if _is_secret_key(k) and isinstance(v, str):
                text, ok = _decrypt_checked(v)
                out[k] = text
                if not ok:
                    unreadable.add(k)
            else:
                out[k] = v
        out.unreadable_keys = frozenset(unreadable)
        return out
    finally:
        await db.close()


async def get_config_masked() -> dict[str, Any]:
    """Return non-secret config values plus a {secret_key: is_set} map.

    Secret values are NEVER decrypted or returned — only their presence is
    reported under the ``_secrets`` key. This is the read path for the UI so
    stored credentials never cross the wire in plaintext.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT key, value FROM config")
        rows = await cursor.fetchall()
        values: dict[str, Any] = {}
        secrets_set: dict[str, bool] = {}
        for r in rows:
            if _is_secret_key(r["key"]):
                secrets_set[r["key"]] = bool(r["value"])
            else:
                values[r["key"]] = r["value"]
        values["_secrets"] = secrets_set
        return values
    finally:
        await db.close()


# Preserve the timestamp on an unchanged account email. It is the lower
# bound for observations attributed to an account with a repeat payout tier.
_UPSERT_CONFIG = """
    INSERT INTO config (key, value, updated_at) VALUES (
        ?, ?, CASE WHEN ? THEN strftime('%Y-%m-%d %H:%M:%f', 'now') ELSE datetime('now') END
    )
    ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
    WHERE NOT ?
       OR config.value IS NOT excluded.value
       OR config.updated_at IS NULL
"""


def _config_write_values(key: str, value: str) -> tuple[str, str, bool, bool]:
    stored = encrypt_value(value) if _is_secret_key(key) else value
    scoped = key.endswith("_email") and catalog.payout_account_key(key.removesuffix("_email")) == key
    return key, stored, scoped, scoped


async def _collector_config_values(db: Any, data: dict[str, str]) -> list[tuple[str, str, bool, bool]]:
    """Re-saving a token unchanged must not look like an account switch.

    Encryption uses a random nonce. Reuse an existing encrypted value only
    for the same nonempty setting of an active token-only collector.
    """
    existing = {}
    if any(_is_secret_key(key) and value for key, value in data.items()):
        cursor = await db.execute("""SELECT key, value FROM config
                                   JOIN collector_accounts ON setting=key""")
        existing = dict(await cursor.fetchall())
    pairs = []
    for key, value in data.items():
        old = existing.get(key, "")
        if value and _is_secret_key(key) and old.startswith(_ENC_PREFIX) and decrypt_value(old) == value:
            pairs.append((key, old, False, False))
        else:
            pairs.append(_config_write_values(key, value))
    return pairs


async def set_config(key: str, value: str) -> None:
    """Upsert a config key-value pair. Secrets are encrypted at rest."""
    db = await _get_db()
    try:
        await db.execute(_UPSERT_CONFIG, (await _collector_config_values(db, {key: value}))[0])
        await db.commit()
    finally:
        await db.close()


async def set_config_if_absent(key: str, value: str) -> None:
    """Set an initial value without overwriting a concurrent update."""
    db = await _get_db()
    try:
        _, stored, scoped, _ = _config_write_values(key, value)
        await db.execute(
            """INSERT INTO config (key, value, updated_at)
               VALUES (?, ?, CASE WHEN ? THEN strftime('%Y-%m-%d %H:%M:%f', 'now') ELSE datetime('now') END)
               ON CONFLICT(key) DO NOTHING""",
            (key, stored, scoped),
        )
        await db.commit()
    finally:
        await db.close()


async def set_config_bulk(data: dict[str, str]) -> None:
    """Upsert multiple config entries at once. Secrets are encrypted at rest."""
    db = await _get_db()
    try:
        pairs = await _collector_config_values(db, data)
        await db.executemany(
            _UPSERT_CONFIG,
            pairs,
        )
        await db.commit()
    finally:
        await db.close()


async def _apply_import_waits(db: Any, *, wait: Collection[str] = (), end_wait: Collection[str] = ()) -> None:
    """Set or clear import-wait markers inside an open transaction."""
    for slug in wait:
        await db.execute(
            "INSERT OR REPLACE INTO config (key, value, updated_at)"
            " SELECT ?, datetime('now'), datetime('now')"
            " WHERE NOT EXISTS (SELECT 1 FROM deployments WHERE slug = ?)",
            (import_waiting_key(slug), slug),
        )
    for slug in end_wait:
        await db.execute(
            "DELETE FROM config WHERE key = ? AND EXISTS (SELECT 1 FROM config WHERE key = ?)",
            (_removed_key(slug), import_waiting_key(slug)),
        )
        await db.execute("DELETE FROM config WHERE key = ?", (import_waiting_key(slug),))


async def set_tariff_config(
    data: dict[str, str],
    expected: dict[str, str] | None = None,
    *,
    wait: Collection[str] = (),
    end_wait: Collection[str] = (),
) -> dict[str, str]:
    """Check the tariff and apply the whole update under the same write lock.

    A matching precondition allows the update. A mismatch leaves every key
    untouched. Report a clear only if the update removes the resolved price.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT key, value FROM config WHERE key IN (?, ?, ?)",
                TARIFF_CONFIG_KEYS,
            )
            stored = dict(await cursor.fetchall())
            price = stored.get("power_price_per_kwh") or stored.get("electricity_price_per_kwh") or ""
            currency = stored.get("power_currency") or ""
            if expected is not None and expected != {"price": price, "currency": currency}:
                await db.rollback()
                return {"status": "conflict", "power_price_per_kwh": price, "power_currency": currency}
            pairs = await _collector_config_values(db, data)
            await db.executemany(
                _UPSERT_CONFIG,
                pairs,
            )
            await _apply_import_waits(db, wait=wait, end_wait=end_wait)
            await db.commit()
            updated = stored | data
            cleared = price and not any(updated.get(key) for key in TARIFF_PRICE_KEYS)
            return {"status": "cleared" if cleared else "saved"}
        except BaseException:
            await db.rollback()
            raise


async def get_config_updated_at() -> dict[str, str]:
    """Return {config_key: ISO timestamp of last write}.

    Values are never returned here - only when each key was last set - so this
    is safe to drive a UI that shows credential age without touching secrets.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT key, updated_at FROM config WHERE updated_at IS NOT NULL")
        return {row["key"]: row["updated_at"] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def delete_config_keys(keys: list[str]) -> None:
    """Delete one or more config entries by key."""
    if not keys:
        return
    db = await _get_db()
    try:
        placeholders = ",".join("?" for _ in keys)
        await db.execute(f"DELETE FROM config WHERE key IN ({placeholders})", keys)
        await db.commit()
    finally:
        await db.close()


# --- Deployments ---


async def save_deployment(
    slug: str,
    container_id: str,
    env_vars_encrypted: str = "",
    status: str = "running",
    spec: dict[str, Any] | None = None,
    worker_id: int | None = None,
) -> None:
    """Record a deployment, including the spec that was actually used.

    ``worker_id`` also records the spec against that worker, which is what a
    redeploy on that worker reads back (see get_deployment_spec). The fleet-wide
    row is still written: it answers "is this service deployed anywhere".

    ``spec`` is serialised and encrypted at rest because it embeds the service's
    environment, which carries credentials. Passing None preserves any spec
    already recorded for this slug rather than blanking it, so a caller that
    only knows the container id (an external service, a status update) cannot
    erase the deployment's memory of itself.
    """
    spec_encrypted = ""
    spec_unserializable = False
    if spec is not None:
        try:
            spec_encrypted = encrypt_value(json.dumps(spec, sort_keys=True))
        except (TypeError, ValueError):
            # Keep a prior spec with the container and environment it describes.
            spec_unserializable = True
            _logger.error(
                "Could not serialise the deployed spec for %s; keeping any previously recorded spec",
                slug,
                exc_info=True,
            )

    seed_key = None
    if spec_encrypted and spec is not None and worker_id is not None:
        from app import catalog

        seed_key = wallet_seed.seed_key(catalog.get_service(slug))
    # The fleet lookup and write need their own SQLite transaction.
    db = await _activity_connect() if seed_key else await _get_db()
    try:
        if seed_key:
            await db.execute("BEGIN IMMEDIATE")
            await _keep_legacy_fleet_wallet(db, slug, seed_key, worker_id)
        await db.execute(
            """
            INSERT INTO deployments
                (slug, container_id, env_vars_encrypted, spec_encrypted, deployed_at, status)
            VALUES (?, ?, ?, ?, datetime('now'), ?)
            ON CONFLICT(slug) DO UPDATE SET
                container_id = excluded.container_id,
                env_vars_encrypted = excluded.env_vars_encrypted,
                spec_encrypted = COALESCE(NULLIF(excluded.spec_encrypted, ''), deployments.spec_encrypted),
                deployed_at = excluded.deployed_at,
                status = excluded.status
            WHERE NOT ? OR COALESCE(deployments.spec_encrypted, '') = ''
            """,
            (slug, container_id, env_vars_encrypted, spec_encrypted, status, spec_unserializable),
        )
        # Deployed or re-added again: a removal recorded earlier no longer holds.
        await db.execute("DELETE FROM config WHERE key = ?", (_removed_key(slug),))
        # Tracked or deployed now: an imported login no longer waits.
        await db.execute("DELETE FROM config WHERE key = ?", (import_waiting_key(slug),))
        if spec is not None and spec_encrypted and worker_id is not None:
            # One prior spec, never a history: the one this replaces, unless it
            # is the same spec again (a retry), which keeps the prior it had.
            cursor = await db.execute(
                "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?",
                (slug, worker_id),
            )
            old = await cursor.fetchone()
            prior = old["spec_encrypted"] if old else None
            if old and _decode_spec(old["spec_encrypted"] or "", slug) == json.loads(json.dumps(spec, sort_keys=True)):
                prior = old["prior_spec_encrypted"]
            await db.execute(
                """
                INSERT OR REPLACE INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at, prior_spec_encrypted)
                VALUES (?, ?, ?, datetime('now'), ?)
                """,
                (slug, worker_id, spec_encrypted, prior),
            )
        await db.commit()
    finally:
        await db.close()


async def _keep_legacy_fleet_wallet(db: Any, slug: str, key: str, worker_id: int) -> None:
    """Keep a fleet-only phrase when another deployment takes its place."""
    cursor = await db.execute("SELECT * FROM deployments WHERE slug = ?", (slug,))
    fleet = await cursor.fetchone()
    if not fleet or not (phrase := _legacy_wallet_phrase(fleet["spec_encrypted"], slug, key)):
        return
    owners = await _fleet_container_owners(db, slug, fleet["container_id"])
    if len(owners) == 1:
        owner = next(iter(owners))
        cursor = await db.execute(
            "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?",
            (slug, owner),
        )
        spec = await cursor.fetchone()
        if spec is None:
            # On the same worker too: the save then keeps this spec as its prior.
            await db.execute(
                "INSERT INTO deployment_specs (slug, worker_id, spec_encrypted, deployed_at) VALUES (?, ?, ?, ?)",
                (slug, owner, fleet["spec_encrypted"], fleet["deployed_at"]),
            )
            return
        # The same worker's save makes its current spec the prior: only that one keeps the phrase.
        kept = [spec["spec_encrypted"]] if owner == worker_id else list(spec)
        if any(_legacy_wallet_phrase(blob, slug, key) == phrase for blob in kept):
            return
    else:
        cursor = await db.execute(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?", (slug, worker_id)
        )
        if not owners and _fleet_spec_matches(await cursor.fetchone(), fleet):
            return
        owner = _UNKNOWN_WALLET_WORKER
    await _retain_phrases(db, slug, owner, {phrase})


def _legacy_wallet_phrase(blob: str | None, slug: str, key: str) -> str:
    env = (_decode_spec(blob or "", slug) or {}).get("env")
    return wallet_seed.normalize(env.get(key)) if isinstance(env, dict) else ""


async def get_deployment_spec(slug: str, worker_id: int | None = None) -> dict[str, Any] | None:
    """Return the spec this service was actually deployed with, or None.

    None means "no record" - a deployment made before this existed, or one whose
    stored spec can no longer be decrypted. Callers must fall back to the
    catalog in that case rather than deploying a half-remembered spec, which
    would be worse than deploying a fresh one.

    With ``worker_id`` the answer is about THAT worker's container, and only
    that. Without it, it is the most recent deploy anywhere, which is enough for
    questions like "is a payout address configured" but never for rebuilding a
    container: another machine's spec carries another machine's env.
    """
    if worker_id is not None:
        return await _worker_deployment_spec(slug, worker_id)
    row = await get_deployment(slug)
    if not row:
        return None
    return _decode_spec(row.get("spec_encrypted") or "", slug)


async def _worker_deployment_spec(slug: str, worker_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?",
            (slug, worker_id),
        )
        row = await cursor.fetchone()
    finally:
        await db.close()
    if row:
        return _decode_spec(row["spec_encrypted"] or "", slug)

    # Deployments recorded before specs were kept per worker live only in the
    # fleet-wide row. That row describes ONE container: the one whose id it
    # recorded. It belongs to this worker only if this worker is running that
    # container right now, which its last heartbeat says. Any other worker gets
    # no record and a catalog rebuild, which asks for missing required values
    # instead of borrowing another machine's.
    legacy = await get_deployment(slug)
    recorded_id = str((legacy or {}).get("container_id") or "")
    if not recorded_id:
        return None
    worker = await get_worker(worker_id)
    if _runs_container((worker or {}).get("containers"), slug, recorded_id):
        return _decode_spec(legacy.get("spec_encrypted") or "", slug)
    return None


def _runs_container(containers_json: str | None, slug: str, recorded_id: str) -> bool:
    """Whether a worker's last heartbeat (its ``containers`` column) shows it running ``recorded_id`` as ``slug``."""
    if not recorded_id:
        return False
    try:
        containers = json.loads(containers_json or "[]")
    except (TypeError, ValueError):
        return False
    for entry in containers if isinstance(containers, list) else []:
        if not isinstance(entry, dict) or entry.get("slug") != slug:
            continue
        short_id = str(entry.get("container_id") or "")
        if len(short_id) >= 12 and recorded_id.startswith(short_id):
            return True
    return False


async def _legacy_deployment_spec(db: Any, slug: str) -> tuple[int, dict[str, Any]] | None:
    """The fleet-wide row's spec and the worker that runs its container, or None.

    A deployment from before specs were kept per worker has its spec only in
    ``deployments``; it belongs to the worker whose heartbeat lists the container
    it recorded, as in _worker_deployment_spec.
    """
    cursor = await db.execute("SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?", (slug,))
    row = await cursor.fetchone()
    recorded_id = str((row["container_id"] if row else "") or "")
    if not recorded_id:
        return None
    cursor = await db.execute("SELECT id, containers FROM workers")
    for worker in await cursor.fetchall():
        if _runs_container(worker["containers"], slug, recorded_id):
            spec = _decode_spec(row["spec_encrypted"] or "", slug)
            return (int(worker["id"]), spec) if spec else None
    return None


async def get_custom_images(slug: str) -> dict[int, str]:
    """The image each worker runs ``slug`` from, where the operator chose one.

    Read from the per-worker records, where a deploy with a custom image stores
    it as ``custom_image``. Workers on the catalog image are absent, so an empty
    answer means every deployment of the service follows the catalog.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT worker_id, spec_encrypted FROM deployment_specs WHERE slug = ?", (slug,))
        rows = await cursor.fetchall()
    finally:
        await db.close()
    images: dict[int, str] = {}
    for row in rows:
        spec = _decode_spec(row["spec_encrypted"] or "", slug) or {}
        custom = spec.get("custom_image")
        if isinstance(custom, str) and custom:
            images[int(row["worker_id"])] = custom
    return images


async def get_deployed_env_values(slug: str, key: str) -> set[str]:
    """Every value of env var ``key`` across the workers ``slug`` is deployed on.

    Read from the per-worker records of workers that still exist, so a container
    made by hand or before specs were kept per worker contributes nothing: an
    empty answer is "not known", never "none deployed".
    """
    db = await _get_db()
    try:
        # Only workers that still exist: deleting a worker leaves its records, and
        # an id nobody runs any more must not be reported as unlinked.
        cursor = await db.execute(
            "SELECT spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id IN (SELECT id FROM workers)",
            (slug,),
        )
        rows = await cursor.fetchall()
    finally:
        await db.close()
    values: set[str] = set()
    for row in rows:
        env = (_decode_spec(row["spec_encrypted"] or "", slug) or {}).get("env") or {}
        value = str(env.get(key) or "").strip() if isinstance(env, dict) else ""
        if value:
            values.add(value)
    return values


def _decode_spec(blob: str, slug: str) -> dict[str, Any] | None:
    if not blob:
        return None
    raw = decrypt_value(blob)
    if not raw:
        # decrypt_value returns "" on a key mismatch and has already logged it.
        _logger.warning("Recorded spec for %s could not be decrypted; falling back to the catalog", slug)
        return None
    try:
        spec = json.loads(raw)
    except ValueError:
        _logger.warning("Recorded spec for %s is not valid JSON; falling back to the catalog", slug)
        return None
    return spec if isinstance(spec, dict) else None


async def get_saved_wallet_phrases(fields: Collection[str]) -> set[str]:
    """Read wallet fields across the owner's credentials and deployment records."""
    db = await _get_db()
    try:
        # Read the fleet row and both worker versions in the same snapshot.
        # Another worker may already have replaced the fleet copy of a seed.
        cursor = await db.execute(
            """
            SELECT key AS name, value, 1 AS is_config FROM config
            UNION
            SELECT slug, spec_encrypted, 0 FROM deployments WHERE spec_encrypted <> ''
            UNION
            SELECT slug, env_vars_encrypted, 0 FROM deployments WHERE env_vars_encrypted <> ''
            UNION
            SELECT slug, spec_encrypted, 0 FROM deployment_specs
            UNION
            SELECT slug, prior_spec_encrypted, 0 FROM deployment_specs WHERE prior_spec_encrypted IS NOT NULL
            """
        )
        rows = await cursor.fetchall()
        cursor = await db.execute("SELECT slug, phrases_encrypted FROM retained_wallet_phrases")
        retained = await cursor.fetchall()
    finally:
        await db.close()

    phrases = {phrase for slug, blob in retained for phrase in _retained_phrases(blob, slug)}
    suffixes = tuple(fields)
    for name, value, is_config in rows:
        if is_config:
            # Saved service credentials prefix their field with the service slug.
            if value and wallet_seed.field_name(name).endswith(suffixes):
                phrases.add(decrypt_value(value))
        elif spec := _decode_spec(value, name):
            phrases.update(_wallet_phrases_in_spec(spec, fields))
    return phrases


def _wallet_phrases_in_spec(value: Any, fields: Collection[str]) -> Iterator[str]:
    if isinstance(value, dict):
        for key, child in value.items():
            if wallet_seed.field_name(key) in fields:
                phrase = child.get("phrase") if isinstance(child, dict) else child
                if isinstance(phrase, str) and phrase:
                    yield phrase
            yield from _wallet_phrases_in_spec(child, fields)
    elif isinstance(value, list):
        for child in value:
            yield from _wallet_phrases_in_spec(child, fields)


async def get_deployments() -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM deployments ORDER BY slug")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def get_deployment(slug: str) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM deployments WHERE slug = ?", (slug,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def remove_deployment(slug: str, worker_id: int | None = None, *, keep_wallet_seed: str | None = None) -> None:
    """Forget a deployment. ``worker_id`` forgets it on that worker only.

    Only that worker's spec goes: the service may still run on other machines,
    and their specs are what their next redeploy needs. The fleet-wide row goes
    too, but only when no other worker still has the service. Collection,
    metrics and the payout registry read that row as "deployed", so dropping it
    while another machine still runs the service stopped its earnings being
    collected. "Still has it" is either a spec recorded for another worker, or
    another worker's last heartbeat listing the service, which also covers
    deployments made before specs were kept per worker.
    """
    db = await _activity_connect() if keep_wallet_seed else await _get_db()
    try:
        if keep_wallet_seed and worker_id is not None:
            await db.execute("BEGIN IMMEDIATE")
            await _keep_removed_wallet(db, slug, worker_id, keep_wallet_seed)
        await _forget_deployment(db, slug, worker_id)
        await db.commit()
    finally:
        await db.close()


def _retained_phrases(blob: str | None, slug: str) -> set[str]:
    decoded = _decode_spec(blob or "", slug) or {}
    return set(decoded.get("phrases") or [])


async def _read_retained_phrases(db: Any, slug: str, worker_id: int) -> set[str]:
    cursor = await db.execute(
        "SELECT phrases_encrypted FROM retained_wallet_phrases WHERE slug = ? AND worker_id = ?", (slug, worker_id)
    )
    row = await cursor.fetchone()
    return _retained_phrases(row["phrases_encrypted"], slug) if row else set()


async def _write_retained_phrases(db: Any, slug: str, worker_id: int, phrases: set[str]) -> None:
    if phrases:
        blob = encrypt_value(json.dumps({"phrases": sorted(phrases)}))
        await db.execute(
            "INSERT OR REPLACE INTO retained_wallet_phrases (slug, worker_id, phrases_encrypted) VALUES (?, ?, ?)",
            (slug, worker_id, blob),
        )
    else:
        await db.execute("DELETE FROM retained_wallet_phrases WHERE slug = ? AND worker_id = ?", (slug, worker_id))


# A retained phrase with no confirmed owner is never installed on a worker.
_UNKNOWN_WALLET_WORKER = 0


async def _retain_phrases(db: Any, slug: str, worker_id: int, phrases: set[str]) -> None:
    if phrases:
        saved = await _read_retained_phrases(db, slug, worker_id)
        if not phrases <= saved:
            await _write_retained_phrases(db, slug, worker_id, saved | phrases)


async def _keep_removed_wallet(db: Any, slug: str, worker_id: int, key: str) -> None:
    cursor = await db.execute(
        "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?",
        (slug, worker_id),
    )
    worker = await cursor.fetchone()
    blobs = list(worker) if worker else []
    cursor = await db.execute("SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?", (slug,))
    fleet = await cursor.fetchone()
    if fleet and (phrase := _legacy_wallet_phrase(fleet["spec_encrypted"], slug, key)):
        owners = await _fleet_container_owners(db, slug, fleet["container_id"])
        if owners == {worker_id} or (not owners and _fleet_spec_matches(worker, fleet)):
            blobs.append(fleet["spec_encrypted"])
        else:
            owner = next(iter(owners)) if len(owners) == 1 else _UNKNOWN_WALLET_WORKER
            await _retain_phrases(db, slug, owner, {phrase})
    await _retain_phrases(
        db, slug, worker_id, {phrase for blob in blobs if (phrase := _legacy_wallet_phrase(blob, slug, key))}
    )


async def _forget_deployment(db: Any, slug: str, worker_id: int | None) -> None:
    # The device ids it ran with stay in the identity ledger as retired, so
    # removing a service no longer forgets them (issue #740).
    await _retire_identities(db, slug, worker_id)
    gone = True
    if worker_id is None:
        # Gone everywhere: each box's record goes with it, or those records
        # would go on claiming the service is deployed on those boxes.
        await db.execute("DELETE FROM deployment_specs WHERE slug = ?", (slug,))
        await db.execute("DELETE FROM deployments WHERE slug = ?", (slug,))
    else:
        await db.execute("DELETE FROM deployment_specs WHERE slug = ? AND worker_id = ?", (slug, worker_id))
        if await _deployed_on_another_worker(db, slug, worker_id):
            gone = False
            # The fleet row stays for the other boxes, but the container it
            # names may be this box's: it no longer runs there, so the row
            # must stop counting as this box's record (_legacy_deployment_spec),
            # or the ids just retired read as still running and come back.
            legacy = await _legacy_deployment_spec(db, slug)
            if legacy and legacy[0] == worker_id:
                await db.execute("UPDATE deployments SET container_id = '' WHERE slug = ?", (slug,))
        else:
            await db.execute("DELETE FROM deployments WHERE slug = ?", (slug,))
    if gone:
        await _record_removed(db, slug)


async def remove_unkept_routed_deployment(slug: str, worker_id: int) -> None:
    """Forget a service routed at deploy on ``worker_id`` once nothing there keeps its record.

    Its copy through its route keeps it, and so does any copy of it whose
    removal is still pending. Own connection and BEGIN IMMEDIATE: the route
    read, the copy check and the delete are one step, so a removal and a new
    deploy through another proxy cannot land between them and lose the new
    deployment's record.
    """
    from app.proxies import route_of

    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?", (slug, worker_id)
            )
            row = await cursor.fetchone()
            route = route_of(_decode_spec(row["spec_encrypted"] or "", slug)) if row else None
            if route is not None:
                cursor = await db.execute(
                    "SELECT 1 FROM proxied_copies WHERE worker_id = ? AND slug = ? "
                    "AND (proxy_id = ? OR removing_since IS NOT NULL) LIMIT 1",
                    (worker_id, slug, route),
                )
                if await cursor.fetchone() is None:
                    await _forget_deployment(db, slug, worker_id)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def list_deployment_placements() -> list[dict[str, Any]]:
    """Every (slug, worker_id, deployed_at) a per-worker deploy record exists for.

    The durable answer to "which box was this service deployed on". Specs are
    not decoded: the caller only needs where, never what.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT slug, worker_id, deployed_at FROM deployment_specs ORDER BY slug, worker_id")
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def list_worker_specs(slug: str | None = None) -> list[dict[str, Any]]:
    """Every per-worker deploy record, of ``slug`` or of every service, decoded: slug, worker_id, spec (or None)."""
    db = await _get_db()
    try:
        query = "SELECT slug, worker_id, spec_encrypted FROM deployment_specs"
        cursor = await (
            db.execute(f"{query} WHERE slug = ? ORDER BY worker_id", (slug,))
            if slug is not None
            else db.execute(f"{query} ORDER BY slug, worker_id")
        )
        rows = [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()
    return [
        {"slug": r["slug"], "worker_id": r["worker_id"], "spec": _decode_spec(r["spec_encrypted"] or "", r["slug"])}
        for r in rows
    ]


async def forget_deployment(slug: str) -> None:
    """Drop every record of ``slug`` being deployed: the fleet row and each box's."""
    await remove_deployment(slug)


async def forget_deployment_if_unchanged(
    slug: str,
    worker_id: int | None,
    deployment: dict[str, Any] | None,
    placements: dict[int, dict[str, Any]],
    workers: list[dict[str, Any]],
) -> Literal["changed", "pending_proxy_removal", "routed_copy"] | None:
    """Forget the deployment the caller checked, or return the reason to keep it."""
    from app.proxies import route_of

    fleet_columns = ("container_id", "deployed_at", "status", "spec_encrypted")
    expected_deployment = None if deployment is None else tuple(deployment.get(key) for key in fleet_columns)
    expected_placements = {wid: row.get("deployed_at") for wid, row in placements.items()}
    inventory_columns = ("id", "status", "last_heartbeat", "containers", "apps", "system_info")
    # A placement-less record can be associated with any worker, even if the
    # caller asked to forget it on one box.
    scope = None if not placements else worker_id
    expected_inventory = {
        row["id"]: tuple(row.get(key) for key in inventory_columns)
        for row in workers
        if scope is None or row["id"] == scope
    }

    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        cursor = await db.execute(
            "SELECT container_id, deployed_at, status, spec_encrypted FROM deployments WHERE slug = ?", (slug,)
        )
        record = await cursor.fetchone()
        if (tuple(record) if record is not None else None) != expected_deployment:
            return "changed"
        cursor = await db.execute(
            "SELECT worker_id, deployed_at, spec_encrypted FROM deployment_specs WHERE slug = ?", (slug,)
        )
        specs = {row["worker_id"]: row for row in await cursor.fetchall()}
        if {wid: row["deployed_at"] for wid, row in specs.items()} != expected_placements:
            return "changed"
        cursor = await db.execute(
            "SELECT id, status, last_heartbeat, containers, apps, system_info FROM workers WHERE ? IS NULL OR id = ?",
            (scope, scope),
        )
        if {row["id"]: tuple(row) for row in await cursor.fetchall()} != expected_inventory:
            return "changed"
        cursor = await db.execute(
            """SELECT proxy_id, worker_id, removing_since FROM proxied_copies
               WHERE slug = ? AND (? IS NULL OR worker_id = ?)""",
            (slug, scope, scope),
        )
        for copy in await cursor.fetchall():
            # A registered copy still owns its routed deployment, even
            # while the earner is missing. Proxy removal clears that record.
            if copy["removing_since"] is not None:
                return "pending_proxy_removal"
            spec_row = specs.get(copy["worker_id"]) if specs else record
            if (
                spec_row is not None
                and route_of(_decode_spec(spec_row["spec_encrypted"] or "", slug)) == copy["proxy_id"]
            ):
                return "routed_copy"
        await _forget_deployment(db, slug, worker_id)
        await db.commit()
        return None


# --- Proxies (app/proxies.py) ---


async def create_proxy(definition: dict[str, Any]) -> int:
    blob = encrypt_value(json.dumps(definition, sort_keys=True))
    db = await _get_db()
    try:
        cursor = await db.execute("INSERT INTO proxies (definition_encrypted) VALUES (?)", (blob,))
        await db.commit()
        return int(cursor.lastrowid)
    finally:
        await db.close()


async def create_proxies(items: list[tuple[dict[str, Any], dict[str, Any]]]) -> list[int]:
    """Add several proxies, each a (definition, state) pair, in one transaction.

    A paste of many proxies (app/proxy_import.py) is added whole or not at all,
    so a failure part way never leaves half a list to find and remove."""
    rows = [
        (encrypt_value(json.dumps(definition, sort_keys=True)), json.dumps(state, sort_keys=True))
        for definition, state in items
    ]
    # Its own connection: on the shared one, another task's commit would also
    # commit the rows written so far, and this rollback would drop that task's
    # pending write. Closing it ends a transaction a cancel left open.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        ids = []
        try:
            for blob, state in rows:
                cursor = await db.execute(
                    "INSERT INTO proxies (definition_encrypted, state) VALUES (?, ?)", (blob, state)
                )
                ids.append(int(cursor.lastrowid))
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
        return ids


async def update_proxy_definition(proxy_id: int, definition: dict[str, Any]) -> bool:
    blob = encrypt_value(json.dumps(definition, sort_keys=True))
    db = await _get_db()
    try:
        cursor = await db.execute("UPDATE proxies SET definition_encrypted = ? WHERE id = ?", (blob, proxy_id))
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


async def update_proxy_state(proxy_id: int, state: dict[str, Any]) -> None:
    db = await _get_db()
    try:
        await db.execute("UPDATE proxies SET state = ? WHERE id = ?", (json.dumps(state, sort_keys=True), proxy_id))
        await db.commit()
    finally:
        await db.close()


def _decode_proxy(row: Any) -> dict[str, Any] | None:
    raw = decrypt_value(row["definition_encrypted"] or "")
    try:
        definition = json.loads(raw) if raw else None
    except ValueError:
        definition = None
    if not isinstance(definition, dict):
        _logger.warning("Proxy %s could not be decrypted or read; it is skipped", row["id"])
        return None
    try:
        state = json.loads(row["state"] or "{}")
    except ValueError:
        state = {}
    return {"id": int(row["id"]), "definition": definition, "state": state if isinstance(state, dict) else {}}


async def get_proxy(proxy_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT id, definition_encrypted, state FROM proxies WHERE id = ?", (proxy_id,))
        row = await cursor.fetchone()
    finally:
        await db.close()
    return _decode_proxy(row) if row else None


async def list_proxies() -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT id, definition_encrypted, state FROM proxies ORDER BY id")
        rows = await cursor.fetchall()
    finally:
        await db.close()
    return [p for p in (_decode_proxy(r) for r in rows) if p is not None]


async def delete_proxy(proxy_id: int) -> bool:
    db = await _get_db()
    try:
        await db.execute("DELETE FROM proxied_copies WHERE proxy_id = ?", (proxy_id,))
        cursor = await db.execute("DELETE FROM proxies WHERE id = ?", (proxy_id,))
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


async def save_proxied_copy(
    proxy_id: int,
    worker_id: int,
    slug: str,
    acknowledged: list[str] | None = None,
    runs_alone: bool | None = None,
) -> None:
    """Record a proxied copy, or clear a re-added one's stop and removal marks.

    ``rename_pending`` is kept: this runs before the worker is asked, so the
    caller clears it only once the rebuild is confirmed. ``acknowledged``
    replaces what was acknowledged for the copy before. ``runs_alone`` (the
    copy gets a tunnel of its own) only ever goes from unknown or 0 to 1 while
    the record lives: a deploy that fails leaves the old container, which may
    run alone, so the mark stays until the copy is removed.
    """
    acks = json.dumps(sorted(set(acknowledged or [])))
    alone = None if runs_alone is None else int(bool(runs_alone))
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO proxied_copies (proxy_id, worker_id, slug, acknowledged, runs_alone) VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(proxy_id, worker_id, slug) DO UPDATE SET stopped_by_cap = 0, removing_since = NULL,
                acknowledged = excluded.acknowledged,
                runs_alone = CASE
                    WHEN excluded.runs_alone IS NULL THEN runs_alone
                    ELSE MAX(COALESCE(runs_alone, 0), excluded.runs_alone)
                END
            """,
            (proxy_id, worker_id, slug, acks, alone),
        )
        await db.commit()
    finally:
        await db.close()


async def mark_proxied_copy_alone(proxy_id: int, worker_id: int, slug: str) -> None:
    """Note that a rebuild gave a copy a tunnel of its own (save_proxied_copy)."""
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE proxied_copies SET runs_alone = 1 WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
            (proxy_id, worker_id, slug),
        )
        await db.commit()
    finally:
        await db.close()


async def list_proxied_copies(proxy_id: int | None = None) -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        if proxy_id is None:
            cursor = await db.execute("SELECT * FROM proxied_copies ORDER BY proxy_id, worker_id, slug")
        else:
            cursor = await db.execute(
                "SELECT * FROM proxied_copies WHERE proxy_id = ? ORDER BY worker_id, slug", (proxy_id,)
            )
        rows = [dict(r) for r in await cursor.fetchall()]
        for row in rows:
            try:
                acks = json.loads(row.get("acknowledged") or "[]")
            except ValueError:
                acks = []
            row["acknowledged"] = [str(a) for a in acks] if isinstance(acks, list) else []
        return rows
    finally:
        await db.close()


async def set_proxied_copy_capped(proxy_id: int, worker_id: int, slug: str, capped: bool) -> None:
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE proxied_copies SET stopped_by_cap = ? WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
            (1 if capped else 0, proxy_id, worker_id, slug),
        )
        await db.commit()
    finally:
        await db.close()


async def set_proxied_copy_rename_pending(proxy_id: int, worker_id: int, slug: str, pending: bool) -> None:
    """Mark a copy as still on its original's old device name, or clear the mark once it is renamed."""
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE proxied_copies SET rename_pending = ? WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
            (1 if pending else 0, proxy_id, worker_id, slug),
        )
        await db.commit()
    finally:
        await db.close()


async def settle_proxied_copy_rename_pending(
    proxy_id: int, worker_id: int, slug: str, built_from: dict[str, Any]
) -> bool:
    """Set a just-deployed copy's rename mark from the spec it was built from.

    Built from the spec its worker records now: the copy has the current
    device names, so the mark is cleared. Built from any other spec: the copy
    is on an outdated name, whoever changed the record and whether or not a
    rename marked it, so the mark is set and a retry rebuilds it from the
    current spec. No record for this worker (get_deployment_spec would say
    None): nothing can rebuild the copy, so the mark is left as it was rather
    than set where no retry could clear it. Own connection and BEGIN
    IMMEDIATE: the check and the update are one step, so a save_deployment
    cannot land between them. Returns whether the mark was cleared.
    """
    try:
        expected = json.loads(json.dumps(built_from, sort_keys=True))
    except (TypeError, ValueError):
        expected = None
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            # The per-worker record, else the fleet-wide one a deployment made
            # before per-worker records still has, read as get_deployment_spec
            # reads it: only while this worker still runs the container it names.
            cursor = await db.execute(
                "SELECT spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?", (slug, worker_id)
            )
            row = await cursor.fetchone()
            stored = row[0] if row else ""
            if not row:
                cursor = await db.execute(
                    "SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?", (slug,)
                )
                legacy = await cursor.fetchone()
                cursor = await db.execute("SELECT containers FROM workers WHERE id = ?", (worker_id,))
                worker = await cursor.fetchone()
                if legacy and _runs_container(worker[0] if worker else None, slug, str(legacy[0] or "")):
                    stored = legacy[1]
            recorded = _decode_spec(stored or "", slug)
            if recorded is None:
                await db.commit()
                return False
            current = expected is not None and recorded == expected
            cursor = await db.execute(
                "UPDATE proxied_copies SET rename_pending = ? WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
                (0 if current else 1, proxy_id, worker_id, slug),
            )
            await db.commit()
            return current and (cursor.rowcount or 0) > 0
        except BaseException:
            await db.rollback()
            raise


async def set_proxied_copy_removing(proxy_id: int, worker_id: int, slug: str, removing: bool) -> None:
    """Mark a copy as asked to be removed and not yet confirmed by its worker, or clear the mark."""
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE proxied_copies SET removing_since = CASE WHEN ? THEN COALESCE(removing_since, datetime('now')) "
            "END WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
            (1 if removing else 0, proxy_id, worker_id, slug),
        )
        await db.commit()
    finally:
        await db.close()


async def delete_proxied_copies_of(worker_id: int, slug: str) -> None:
    """Every proxied copy of ``slug`` on one worker, after the service itself was removed there."""
    db = await _get_db()
    try:
        await db.execute("DELETE FROM proxied_copies WHERE worker_id = ? AND slug = ?", (worker_id, slug))
        await _retire_identity_rows(db, slug, worker_id, proxied=True)
        await db.commit()
    finally:
        await db.close()


async def delete_proxied_copy(proxy_id: int, worker_id: int, slug: str) -> bool:
    db = await _get_db()
    try:
        cursor = await db.execute(
            "DELETE FROM proxied_copies WHERE proxy_id = ? AND worker_id = ? AND slug = ?",
            (proxy_id, worker_id, slug),
        )
        await _retire_identity_rows(db, slug, worker_id, instances=[f"p{int(proxy_id)}"])
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


# --- Pending device registrations ---


async def save_pending_device_link(slug: str, device_id: str, name: str, next_at: str) -> None:
    """Remember a registration to retry; a second save of a live one keeps its first try."""
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO pending_device_links (slug, device_id, name, next_at) VALUES (?, ?, ?, ?)
            ON CONFLICT(slug, device_id) DO UPDATE SET name = excluded.name, gave_up = 0,
                -- A row that had given up starts a new day of retries; a live one
                -- keeps its window and its earliest next try.
                first_at = CASE WHEN pending_device_links.gave_up THEN datetime('now')
                                ELSE pending_device_links.first_at END,
                attempts = CASE WHEN pending_device_links.gave_up THEN 0 ELSE pending_device_links.attempts END,
                next_at = CASE WHEN pending_device_links.gave_up THEN excluded.next_at
                               ELSE MIN(pending_device_links.next_at, excluded.next_at) END
            """,
            (slug, device_id, name, next_at),
        )
        await db.commit()
    finally:
        await db.close()


async def list_pending_device_links() -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM pending_device_links ORDER BY next_at")
        return [dict(row) for row in await cursor.fetchall()]
    finally:
        await db.close()


async def update_pending_device_link(slug: str, device_id: str, *, attempts: int, next_at: str, gave_up: bool) -> None:
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE pending_device_links SET attempts = ?, next_at = ?, gave_up = ? WHERE slug = ? AND device_id = ?",
            (attempts, next_at, int(gave_up), slug, device_id),
        )
        await db.commit()
    finally:
        await db.close()


async def delete_pending_device_link(slug: str, device_id: str) -> None:
    db = await _get_db()
    try:
        await db.execute("DELETE FROM pending_device_links WHERE slug = ? AND device_id = ?", (slug, device_id))
        await db.commit()
    finally:
        await db.close()


# --- Custom services ---


async def save_custom_service(slug: str, definition: dict[str, Any]) -> None:
    """Create or replace a custom service definition, encrypted whole."""
    blob = encrypt_value(json.dumps(definition, sort_keys=True))
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO custom_services (slug, definition_encrypted) VALUES (?, ?)
            ON CONFLICT(slug) DO UPDATE SET
                definition_encrypted = excluded.definition_encrypted,
                updated_at = datetime('now')
            """,
            (slug, blob),
        )
        await db.commit()
    finally:
        await db.close()


def _decode_custom(blob: str, slug: str) -> dict[str, Any] | None:
    raw = decrypt_value(blob or "")
    try:
        definition = json.loads(raw) if raw else None
    except ValueError:
        definition = None
    if not isinstance(definition, dict):
        _logger.warning("Custom service %s could not be decrypted or read; it is skipped", slug)
        return None
    return definition


async def get_custom_service(slug: str) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT definition_encrypted FROM custom_services WHERE slug = ?", (slug,))
        row = await cursor.fetchone()
    finally:
        await db.close()
    return _decode_custom(row["definition_encrypted"], slug) if row else None


async def list_custom_services() -> list[dict[str, Any]]:
    """Every readable custom service as ``{"slug", "definition"}``, by slug."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT slug, definition_encrypted FROM custom_services ORDER BY slug")
        rows = await cursor.fetchall()
    finally:
        await db.close()
    out: list[dict[str, Any]] = []
    for row in rows:
        definition = _decode_custom(row["definition_encrypted"], row["slug"])
        if definition is not None:
            out.append({"slug": row["slug"], "definition": definition})
    return out


async def custom_service_slugs() -> set[str]:
    """Every slug ever used, readable, unreadable or deleted, so a new slug never reuses one."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT slug FROM custom_services UNION SELECT slug FROM custom_service_tombstones")
        return {row["slug"] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def delete_custom_service(slug: str) -> bool:
    db = await _get_db()
    try:
        cursor = await db.execute("DELETE FROM custom_services WHERE slug = ?", (slug,))
        if (cursor.rowcount or 0) > 0:
            await db.execute("INSERT OR IGNORE INTO custom_service_tombstones (slug) VALUES (?)", (slug,))
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


# --- Import drafts ---


class EphemeralKeyError(RuntimeError):
    """Refused: the encryption key would not survive a restart."""


async def save_import_draft(slug: str, source: str, env: dict[str, str]) -> None:
    """Store an imported service's env, encrypted whole, replacing any earlier one.

    Refused under an ephemeral key, like the plaintext re-encryption pass: a
    credential encrypted now would be unreadable after the next restart.
    """
    if _fernet_key_is_ephemeral:
        raise EphemeralKeyError(t("err.database.credential_encryption_key_temporary"))
    blob = encrypt_value(json.dumps(env, sort_keys=True))
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO import_drafts (slug, source, env_encrypted) VALUES (?, ?, ?)
            ON CONFLICT(slug) DO UPDATE SET
                source = excluded.source,
                env_encrypted = excluded.env_encrypted,
                imported_at = datetime('now')
            """,
            (slug, source, blob),
        )
        await db.commit()
    finally:
        await db.close()


def _decode_draft(row: Any) -> dict[str, str] | None:
    raw = decrypt_value(row["env_encrypted"] or "")
    try:
        env = json.loads(raw) if raw else None
    except ValueError:
        env = None
    if not isinstance(env, dict):
        _logger.warning("Import draft for %s could not be decrypted or read; it is skipped", row["slug"])
        return None
    return {str(k): str(v) for k, v in env.items()}


async def get_import_draft(slug: str) -> dict[str, Any] | None:
    """``{"slug", "source", "imported_at", "env"}`` with the env decrypted, or None."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT slug, source, env_encrypted, imported_at FROM import_drafts WHERE slug = ?", (slug,)
        )
        row = await cursor.fetchone()
    finally:
        await db.close()
    if not row:
        return None
    env = _decode_draft(row)
    if env is None:
        return None
    return {"slug": row["slug"], "source": row["source"], "imported_at": row["imported_at"], "env": env}


async def list_import_drafts() -> list[dict[str, Any]]:
    """Every readable draft, keys only: ``{"slug", "source", "imported_at", "keys"}``."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT slug, source, env_encrypted, imported_at FROM import_drafts ORDER BY slug")
        rows = await cursor.fetchall()
    finally:
        await db.close()
    out = []
    for row in rows:
        env = _decode_draft(row)
        if env is not None:
            out.append(
                {"slug": row["slug"], "source": row["source"], "imported_at": row["imported_at"], "keys": sorted(env)}
            )
    return out


async def delete_import_draft(slug: str) -> bool:
    db = await _get_db()
    try:
        cursor = await db.execute("DELETE FROM import_drafts WHERE slug = ?", (slug,))
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


# A service the user removed from the whole fleet. The startup backfill
# (main._track_fully_configured_services) gives every service with saved
# credentials a tracking row, so without this a removal came back as
# "deployed" on the next restart. Kept in config, underscore-prefixed like
# _last_vacuum_at so it can never read as a credential; cleared by the next
# save_deployment for the slug (a deploy, or saving its credentials again).
_REMOVED_PREFIX = "_removed_deployment:"


def _removed_key(slug: str) -> str:
    return f"{_REMOVED_PREFIX}{slug}"


async def _record_removed(db: Any, slug: str) -> None:
    await db.execute(
        "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, datetime('now'), datetime('now'))",
        (_removed_key(slug),),
    )


# An earnings login an import stored, waiting for the owner. The import writes
# the login next to its draft, before anything runs, so tracking it at once
# showed the service as running outside the fleet and its daily reward as due
# while nothing ran and no provider had answered. Kept on the login, in config
# like _REMOVED_PREFIX, so it outlives a forgotten draft and a restart. Set
# only by set_earnings_login, in the transaction that writes the login. Ended
# by saving the login in Settings (set_earnings_login again), by the next
# save_deployment for the slug (a deploy) and by clearing the login.
IMPORT_WAITING_PREFIX = "_import_waiting:"


def import_waiting_key(slug: str) -> str:
    return f"{IMPORT_WAITING_PREFIX}{slug}"


async def set_earnings_login(
    data: dict[str, str], *, wait: Collection[str] = (), end_wait: Collection[str] = ()
) -> None:
    """Store an earnings login and its wait in one transaction.

    The only write that sets or ends a wait. ``wait`` names the services an
    import wrote the login for: each waits, unless it already has a deployment
    row, which collects it as before. ``end_wait`` names the services the owner
    saved in Settings: those that wait stop waiting, and a removal recorded
    before the import goes with it, so that Save tracks the login. A failure
    writes none of it, so a retried import never finds a login without its wait.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            await db.executemany(_UPSERT_CONFIG, await _collector_config_values(db, data))
            await _apply_import_waits(db, wait=wait, end_wait=end_wait)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def import_waiting_slugs() -> set[str]:
    """Services whose earnings login came from an import and waits for a deploy or a save in Settings."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT key FROM config WHERE key LIKE ?", (IMPORT_WAITING_PREFIX + "%",))
        return {row["key"][len(IMPORT_WAITING_PREFIX) :] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def removed_slugs() -> set[str]:
    """Services removed from the whole fleet and not deployed or re-added since."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT key FROM config WHERE key LIKE ?", (_REMOVED_PREFIX + "%",))
        return {row["key"][len(_REMOVED_PREFIX) :] for row in await cursor.fetchall()}
    finally:
        await db.close()


def _worker_is_blind(raw: Any) -> bool:
    """A Docker host that explicitly reported docker_available=False (placement.docker_lost)."""
    from app import placement

    return placement.docker_lost({"system_info": raw})


async def _deployed_on_another_worker(db: Any, slug: str, worker_id: int) -> bool:
    cursor = await db.execute(
        "SELECT 1 FROM deployment_specs WHERE slug = ? AND worker_id != ? LIMIT 1",
        (slug, worker_id),
    )
    if await cursor.fetchone():
        return True
    cursor = await db.execute("SELECT containers, system_info FROM workers WHERE id != ?", (worker_id,))
    for row in await cursor.fetchall():
        if _worker_is_blind(row["system_info"]):
            # A Docker host that cannot read its socket lists nothing, so it
            # may well still run the service: not a fleet-wide removal.
            return True
        try:
            containers = json.loads(row["containers"] or "[]")
        except (TypeError, ValueError):
            continue
        if isinstance(containers, list) and any(
            isinstance(entry, dict) and entry.get("slug") == slug for entry in containers
        ):
            return True
    return False


# --- Users ---


async def has_any_users() -> bool:
    """Check if any user accounts exist (for first-run detection)."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT COUNT(*) as cnt FROM users")
        row = await cursor.fetchone()
        return row["cnt"] > 0
    finally:
        await db.close()


async def create_user(username: str, hashed_password: str, role: str = "viewer") -> int:
    db = await _get_db()
    try:
        cursor = await db.execute(
            "INSERT INTO users (username, password, role) VALUES (?, ?, ?)",
            (username, hashed_password, role),
        )
        await db.commit()
        return cursor.lastrowid
    finally:
        await db.close()


async def create_first_owner(username: str, hashed_password: str) -> int | None:
    """Atomically create the first owner account.

    Returns the new id, or ``None`` if any account already exists (lost the
    first-run race). The ``INSERT ... WHERE NOT EXISTS`` makes the "one owner per
    setup token" guarantee safe against two concurrent first-run registrations,
    which a check-then-act (``has_any_users()`` then ``create_user()``) could not.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "INSERT INTO users (username, password, role) SELECT ?, ?, 'owner' WHERE NOT EXISTS (SELECT 1 FROM users)",
            (username, hashed_password),
        )
        await db.commit()
        if cursor.rowcount != 1:
            return None
        return cursor.lastrowid
    finally:
        await db.close()


async def get_user_by_username(username: str) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM users WHERE username = ?", (username,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def get_user_by_id(user_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM users WHERE id = ?", (user_id,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def list_users() -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT id, username, role, created_at FROM users ORDER BY id")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def list_users_with_pwd_epoch() -> list[dict[str, Any]]:
    """Return [{id, password_changed_at}, ...] for warming the auth pwd-epoch cache."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT id, password_changed_at FROM users")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def update_user_role(user_id: int, role: str) -> None:
    db = await _get_db()
    try:
        await db.execute("UPDATE users SET role = ? WHERE id = ?", (role, user_id))
        await db.commit()
    finally:
        await db.close()


async def delete_user(user_id: int) -> None:
    db = await _get_db()
    try:
        await db.execute("DELETE FROM users WHERE id = ?", (user_id,))
        await db.commit()
    finally:
        await db.close()


# Kept in sync with auth.SESSION_MAX_AGE (30 days); duplicated as a plain constant
# so this module doesn't import auth (which would create a cycle).
_SESSION_MAX_AGE_SECONDS = 60 * 60 * 24 * 30


async def revoke_user_sessions(user_id: int, revoked_before: float) -> None:
    """Durably invalidate a user's outstanding session cookies.

    Records that any session token for ``user_id`` issued before ``revoked_before``
    must be rejected. This table has no FK to ``users``, so the revocation outlives
    a deleted row and is restored into auth's in-memory epoch cache at startup —
    that is what stops a deleted/demoted account's still-valid 30-day cookie from
    regaining access after a UI restart. The write is monotonic (an older timestamp
    can never lower an existing revocation), and rows whose window has fully elapsed
    are pruned since the tokens they guarded have themselves expired.
    """
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO session_revocations (user_id, revoked_before)
            VALUES (?, ?)
            ON CONFLICT(user_id) DO UPDATE SET revoked_before = excluded.revoked_before
            WHERE excluded.revoked_before > session_revocations.revoked_before
            """,
            (user_id, revoked_before),
        )
        await db.execute(
            "DELETE FROM session_revocations WHERE revoked_before < ?",
            (revoked_before - _SESSION_MAX_AGE_SECONDS,),
        )
        await db.commit()
    finally:
        await db.close()


async def list_session_revocations() -> list[dict[str, Any]]:
    """Return [{user_id, revoked_before}, ...] for warming the auth epoch cache."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT user_id, revoked_before FROM session_revocations")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def update_user_password(user_id: int, hashed_password: str, *, unless_owner: bool = False) -> bool:
    """Update a user's password and record the change timestamp.

    With ``unless_owner`` the row is left alone if it is an owner at the moment of
    the write, so a role change made after the caller's check still counts (issue
    #762). Returns whether a row changed.
    """
    import time

    sql = "UPDATE users SET password = ?, password_changed_at = ? WHERE id = ?"
    if unless_owner:
        sql += " AND role != 'owner'"
    db = await _get_db()
    try:
        cursor = await db.execute(sql, (hashed_password, time.time(), user_id))
        await db.commit()
        return cursor.rowcount > 0
    finally:
        await db.close()


# --- User Preferences ---


# The appearance choices user_preferences.theme accepts, and what a user who
# never chose gets. Both come from app/themes.json, the one list.
THEMES = themes.THEMES
DEFAULT_THEME = themes.DEFAULT_THEME


async def get_user_preferences(user_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM user_preferences WHERE user_id = ?", (user_id,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def save_user_preferences(
    user_id: int,
    setup_mode: str | None = None,
    selected_categories: str | None = None,
    timezone: str | None = None,
    setup_completed: bool | None = None,
    theme: str | None = None,
    language: str | None = None,
) -> None:
    """Upsert the fields that were passed; a None field keeps its stored value.

    One statement, no read first: a theme click and the wizard's step-4 POST can
    land together, and a read-modify-write would let one undo the other.
    ``language="auto"`` clears the choice, so the browser's language applies again.
    """
    done = None if setup_completed is None else int(setup_completed)
    db = await _get_db()
    try:
        await db.execute(
            """
            INSERT INTO user_preferences
                (user_id, setup_mode, selected_categories, timezone, setup_completed, theme, language, updated_at)
            VALUES (?1, COALESCE(?2, 'fresh'), COALESCE(?3, '[]'), COALESCE(?4, 'UTC'), COALESCE(?5, 0), ?6,
                    NULLIF(?7, 'auto'), datetime('now'))
            ON CONFLICT(user_id) DO UPDATE SET
                setup_mode = COALESCE(?2, setup_mode),
                selected_categories = COALESCE(?3, selected_categories),
                timezone = COALESCE(?4, timezone),
                setup_completed = COALESCE(?5, setup_completed),
                theme = COALESCE(?6, theme),
                language = CASE WHEN ?7 IS NULL THEN language ELSE NULLIF(?7, 'auto') END,
                updated_at = datetime('now')
            """,
            (user_id, setup_mode, selected_categories, timezone, done, theme, language),
        )
        await db.commit()
    finally:
        await db.close()


async def mark_setup_completed(user_id: int) -> None:
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE user_preferences SET setup_completed = 1, updated_at = datetime('now') WHERE user_id = ?",
            (user_id,),
        )
        await db.commit()
    finally:
        await db.close()


# --- Workers (Fleet) ---


async def upsert_worker(
    client_id: str,
    name: str = "",
    url: str = "",
    containers: str = "[]",
    apps: str = "[]",
    system_info: str = "{}",
    *,
    only_row: int | None = None,
    only_new: bool = False,
) -> int | None:
    """Register or update a worker by client_id (see _upsert_worker).

    A heartbeat for a known row writes system_info under that worker's
    proxied-copy cleanup lock, so no cleanup runs between its write and the
    reset of the cleanups' rewrite chain. A first enrolment has no chain.
    """
    lock = _proxied_cleanup_lock(only_row) if only_row is not None else contextlib.nullcontext()
    async with lock:
        return await _upsert_worker(
            client_id, name, url, containers, apps, system_info, only_row=only_row, only_new=only_new
        )


async def _upsert_worker(
    client_id: str,
    name: str = "",
    url: str = "",
    containers: str = "[]",
    apps: str = "[]",
    system_info: str = "{}",
    *,
    only_row: int | None = None,
    only_new: bool = False,
) -> int | None:
    """Register or update a worker by client_id. Returns the worker ID.

    With ``only_new`` the row is created and nothing is updated: None means a
    row for this client id appeared since the caller looked. With ``only_row``
    nothing is created, and only that row is updated: None means it is gone.
    A heartbeat passes the row its token or key was checked against, so a
    removal meanwhile does not bring the row back without its key, and a
    worker enrolled under the same client id since does not take this
    heartbeat's address. Row ids are AUTOINCREMENT, so an id is never reused
    for a later row.
    """
    db = await _get_db()
    try:
        if only_new:
            cursor = await db.execute(
                "INSERT INTO workers (client_id, name, url, containers, apps, system_info, status, last_heartbeat) "
                "VALUES (?, ?, ?, ?, ?, ?, 'online', datetime('now')) ON CONFLICT(client_id) DO NOTHING",
                (client_id, name, url, containers, apps, system_info),
            )
            await db.commit()
            return cursor.lastrowid if cursor.rowcount else None
        values = (
            "VALUES (?, ?, ?, ?, ?, ?, 'online', datetime('now'))"
            if only_row is None
            else "SELECT ?, ?, ?, ?, ?, ?, 'online', datetime('now') WHERE EXISTS "
            "(SELECT 1 FROM workers WHERE client_id = ?1 AND id = ?7)"
        )
        cursor = await db.execute(
            """
            INSERT INTO workers (client_id, name, url, containers, apps, system_info, status, last_heartbeat)
            """
            + values
            + """
            ON CONFLICT(client_id) DO UPDATE SET
                -- Never replace a name we already have with a Docker container ID.
                --
                -- Inside a container, socket.gethostname() returns the first 12
                -- hex characters of the container ID, and Docker regenerates that
                -- on every recreate -- which is what an image bump does. So a
                -- worker with no CASHPILOT_WORKER_NAME set reported a brand-new
                -- meaningless name after every upgrade, and the fleet page's
                -- labels churned while the machines had not changed at all.
                -- Observed live: three workers renamed themselves during a
                -- routine 1.10.1 -> 1.11.34 roll.
                --
                -- The worker's IDENTITY is already protected from this
                -- (worker_api._name_is_ephemeral guards client_id); this is the
                -- display name, which was not.
                --
                -- GLOB matches the whole string, so 12 character classes means
                -- exactly 12 hex characters -- the container-ID shape and
                -- nothing else. A real hostname, or anything the user set, is
                -- kept and wins.
                name = CASE
                    WHEN excluded.name GLOB '[0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f][0-9a-f]' AND COALESCE(workers.name, '') != ''
                        THEN workers.name
                    ELSE excluded.name
                END,
                url = excluded.url,
                containers = excluded.containers,
                apps = excluded.apps,
                system_info = excluded.system_info,
                status = 'online',
                last_heartbeat = datetime('now')
            """,
            (client_id, name, url, containers, apps, system_info) + (() if only_row is None else (only_row,)),
        )
        await db.commit()
        if only_row is not None:
            cursor = await db.execute("SELECT id FROM workers WHERE id = ? AND client_id = ?", (only_row, client_id))
        else:
            cursor = await db.execute("SELECT id FROM workers WHERE client_id = ?", (client_id,))
        row = await cursor.fetchone()
        if row:
            # A heartbeat wrote system_info: no cleanup before it may chain onto it.
            _proxied_cleanup_rewrites.pop(row["id"], None)
        return row["id"] if row else None
    finally:
        await db.close()


async def forget_reported_service(worker_id: int, slug: str, reported: str | None) -> None:
    """Drop ``slug`` from the containers this worker last reported, once it has removed them.

    Without this the removed service counted as running on that box until its
    next heartbeat, up to a minute, and deleting a custom service was refused
    as still deployed. ``reported`` is the stored list as read when the worker
    confirmed the removal. Written only if no heartbeat replaced that list
    since: a newer list is the worker's own word and wins, even when it lists
    ``slug`` again because a new deploy started it.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT containers FROM workers WHERE id = ?", (worker_id,))
        row = await cursor.fetchone()
        if not row or row["containers"] != reported:
            return
        # upsert_worker stores a JSON list; anything else raises or matches no
        # entry, so the row is never rewritten from it.
        containers = json.loads(row["containers"] or "[]")
        kept = [c for c in containers if not (isinstance(c, dict) and c.get("slug") == slug)]
        if len(kept) == len(containers):
            return
        await db.execute(
            "UPDATE workers SET containers = ? WHERE id = ? AND containers = ?",
            (json.dumps(kept), worker_id, row["containers"]),
        )
        await db.commit()
    finally:
        await db.close()


#: Per worker: the system_info texts this process's own proxied-copy cleanups
#: wrote since the worker's last heartbeat, each mapped from the text it
#: replaced. A cleanup that read its snapshot before another cleanup's write
#: follows this chain to the current text; upsert_worker empties it, so a
#: heartbeat breaks the chain even when its text equals a cleanup's.
_proxied_cleanup_rewrites: dict[int, dict[str, str]] = {}
_proxied_cleanup_locks: dict[int, asyncio.Lock] = {}


def _proxied_cleanup_lock(worker_id: int) -> asyncio.Lock:
    lock = _proxied_cleanup_locks.get(worker_id)
    if lock is None:
        lock = _proxied_cleanup_locks[worker_id] = asyncio.Lock()
    return lock


async def forget_reported_proxied_copy(
    worker_id: int,
    proxy_id: int | None,
    slug: str,
    reported_info: str | None,
) -> None:
    """Drop a confirmed-removed proxied copy from ``system_info.proxied`` on ``worker_id``.

    Written only if no newer heartbeat replaced ``system_info`` since
    ``reported_info`` was read, so newer observations and copies on other
    workers or other proxies are preserved. Another cleanup's write since then
    is no heartbeat: cleanups of one worker run one at a time, and each prunes
    the text the one before it wrote.
    """
    if reported_info is None:
        return
    async with _proxied_cleanup_lock(worker_id):
        await _forget_reported_proxied_copy(worker_id, proxy_id, slug, reported_info)


async def _forget_reported_proxied_copy(
    worker_id: int,
    proxy_id: int | None,
    slug: str,
    reported_info: str,
) -> None:
    from app import egress

    rewrites = _proxied_cleanup_rewrites.setdefault(worker_id, {})
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT system_info FROM workers WHERE id = ?", (worker_id,))
        row = await cursor.fetchone()
        if not row:
            return
        seen = reported_info
        for _ in range(len(rewrites)):
            if seen == row["system_info"] or seen not in rewrites:
                break
            seen = rewrites[seen]
        if seen != row["system_info"]:
            return
        info = json.loads(row["system_info"] or "{}")
        if not isinstance(info, dict):
            return
        proxied = info.get("proxied")
        if not isinstance(proxied, list):
            return
        kept = [
            e
            for e in proxied
            if not (
                isinstance(e, dict)
                and egress.container_slug(e) == slug
                and (proxy_id is None or e.get("proxy_id") == proxy_id)
            )
        ]
        if len(kept) == len(proxied):
            return
        updated = json.dumps({**info, "proxied": kept})
        # Recorded before the write, so a heartbeat that commits after it
        # clears it (upsert_worker); a write that a heartbeat beat takes it back.
        if len(rewrites) >= 64:
            rewrites.clear()
        rewrites[row["system_info"]] = updated
        cursor = await db.execute(
            "UPDATE workers SET system_info = ? WHERE id = ? AND system_info = ?",
            (updated, worker_id, row["system_info"]),
        )
        await db.commit()
        if not cursor.rowcount:
            rewrites.pop(row["system_info"], None)
    finally:
        await db.close()


async def get_worker(worker_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM workers WHERE id = ?", (worker_id,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def get_worker_id(client_id: str) -> int | None:
    """The row id of the worker with this client id, or None."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT id FROM workers WHERE client_id = ?", (client_id,))
        row = await cursor.fetchone()
        return row["id"] if row else None
    finally:
        await db.close()


async def move_worker_client_id(row_id: int, old: str, new: str) -> bool:
    """Give worker row ``row_id`` the client id ``new`` in place of ``old``. Returns whether it moved.

    A phone that paired before the Android app had an install id is known by a
    name that holds part of its Android ID. It now has a random install id, and this moves its row to
    that id, so the server keeps one worker with its id, key, history and
    settings, and the phone can stop sending the old name.

    One transaction. It moves nothing when the row no longer has ``old`` or a
    row with ``new`` exists, because two rows cannot share one id. A row that
    has ``new`` already counts as moved: a report that overlapped the move. What is keyed
    on the client id moves with the row: the per-worker settings
    (``worker_<id>_<setting>``), a token's binding, earnings readings the
    client pushed under its id and its worker and Docker alerts. Every other table keys a worker on its row id.
    """
    if not old or not new or old == new:
        return False
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute("SELECT client_id FROM workers WHERE id = ?", (row_id,))
            found = await cursor.fetchone()
            if found is not None and found["client_id"] == new:
                # A report that overlapped the move: the row is where it asked.
                await db.rollback()
                return True
            if found is None or found["client_id"] != old:
                await db.rollback()
                return False
            cursor = await db.execute("SELECT 1 FROM workers WHERE client_id = ?", (new,))
            if await cursor.fetchone() is not None:
                await db.rollback()
                return False
            await db.execute("UPDATE workers SET client_id = ? WHERE id = ?", (new, row_id))
            await db.execute("UPDATE enrollment_tokens SET client_id = ? WHERE client_id = ?", (new, old))
            if "server" in (old, new):
                await db.rollback()
                return False
            await db.execute("UPDATE source_accounts SET source = ? WHERE source = ?", (new, old))
            await db.execute("UPDATE earnings SET source = ? WHERE source = ?", (new, old))
            # An offline alert stored under the old id would never clear, and
            # would show the old name in the bell for good.
            await db.execute(
                "UPDATE alerts SET subject = ? WHERE kind IN ('worker', 'docker') AND subject = ?", (new, old)
            )
            # Settings keys are "worker_<client id>_<setting>". substr, not LIKE,
            # because an old id may hold "_" or "%". A key that belongs to another
            # worker whose id starts with "<old>_" stays where it is.
            prefix = f"worker_{old}_"
            cursor = await db.execute("SELECT key FROM config WHERE substr(key, 1, ?) = ?", (len(prefix), prefix))
            keys = [r["key"] for r in await cursor.fetchall()]
            cursor = await db.execute(
                "SELECT client_id FROM workers WHERE substr(client_id, 1, ?) = ? AND id != ?",
                (len(old) + 1, f"{old}_", row_id),
            )
            others = [f"worker_{r['client_id']}_" for r in await cursor.fetchall()]
            for key in keys:
                if any(key.startswith(o) for o in others):
                    continue
                moved = f"worker_{new}_{key[len(prefix) :]}"
                await db.execute(
                    "INSERT OR REPLACE INTO config (key, value, updated_at) "
                    "SELECT ?, value, updated_at FROM config WHERE key = ?",
                    (moved, key),
                )
                await db.execute("DELETE FROM config WHERE key = ?", (key,))
            await db.commit()
            return True
        except BaseException:
            await db.rollback()
            raise


async def move_worker_alerts(old: str, new: str) -> None:
    """Move the worker and Docker alerts stored under client id ``old`` to ``new``."""
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("UPDATE alerts SET subject = ? WHERE kind IN ('worker', 'docker') AND subject = ?", (new, old))
        await db.commit()


async def get_worker_status_and_name(client_id: str) -> tuple[str, str] | None:
    """The (status, display name) a worker had BEFORE its next upsert.

    The heartbeat route needs the pre-upsert state to detect an
    offline -> online recovery — upsert_worker unconditionally writes
    'online', so after it runs the transition is no longer observable.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT status, name FROM workers WHERE client_id = ?", (client_id,))
        row = await cursor.fetchone()
        return (row["status"], row["name"]) if row else None
    finally:
        await db.close()


async def list_workers() -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM workers ORDER BY name")
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def set_worker_status(worker_id: int, status: str) -> None:
    db = await _get_db()
    try:
        await db.execute("UPDATE workers SET status = ? WHERE id = ?", (status, worker_id))
        await db.commit()
    finally:
        await db.close()


async def mark_worker_offline_if_unchanged(worker_id: int, expected_heartbeat: str) -> bool:
    """Mark a worker offline only if no heartbeat landed since the sweep read it.

    The stale-worker sweep reads the row, decides, then writes — and a recovery
    heartbeat can land in that gap. An unconditional write would flip a worker
    that JUST came back to offline and alert on it, exactly at its moment of
    recovery. Conditioning on the heartbeat value the sweep based its decision
    on makes the decide-and-write atomic: if anything moved, the update matches
    nothing and the sweep simply reconsiders in two minutes.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "UPDATE workers SET status = 'offline' WHERE id = ? AND last_heartbeat = ? AND status = 'online'",
            (worker_id, expected_heartbeat),
        )
        await db.commit()
        return cursor.rowcount == 1
    finally:
        await db.close()


async def delete_worker(worker_id: int) -> None:
    # Own connection and BEGIN IMMEDIATE: the retirements, the token unbind and
    # the deletes land together or not at all. On the shared connection a
    # cancelled removal left its writes pending for the next commit, which could
    # unbind a token from a worker that was never removed.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            await _delete_worker_rows(db, worker_id)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
    # Its Activity history goes with it (own connection, secure_delete), so a
    # removed box leaves none of its traffic behind. A failure here must not
    # undo the removal; the raw addresses still expire within a day.
    try:
        await delete_activity(worker_id)
    except Exception as exc:  # noqa: BLE001
        _logger.warning("Could not delete the Activity rows of worker %s: %s", worker_id, type(exc).__name__)


async def _delete_worker_rows(db: aiosqlite.Connection, worker_id: int) -> None:
    # The device ids it ran with become retired, not stuck as "in use" on a
    # box that is gone: they stay in the list and the deploy form offers
    # them for the replacement box (issue #740). A deploy record from before
    # the ledger is kept as retired first, as a removal does: its own, or the
    # fleet-wide row of one from before per-worker records, if this box runs it.
    cursor = await db.execute(
        "SELECT slug FROM deployment_specs WHERE worker_id = ? UNION SELECT slug FROM deployments", (worker_id,)
    )
    for (slug,) in await cursor.fetchall():
        await _retire_identities(db, slug, worker_id)
    await db.execute(
        "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') "
        "WHERE worker_id = ? AND status = 'active'",
        (worker_id,),
    )
    # A token that enrolled it no longer speaks for its client id: the same box
    # may come back with the shared key or a new token, and the old token must
    # neither refuse that enrolment nor fetch its key.
    await db.execute(
        "UPDATE enrollment_tokens SET client_id = NULL WHERE client_id = (SELECT client_id FROM workers WHERE id = ?)",
        (worker_id,),
    )
    # Managed mode is a permission the owner gave this worker. A worker that
    # joins again under the same client id starts in announce, as a new one does.
    await db.execute(
        "DELETE FROM config WHERE key = 'worker_' || (SELECT client_id FROM workers WHERE id = ?) || '_upgrade_mode'",
        (worker_id,),
    )
    await db.execute("DELETE FROM workers WHERE id = ?", (worker_id,))
    # Its proxied copies go with it; a row left behind could never be removed
    # through a worker that no longer exists, and would block deleting its proxy.
    await db.execute("DELETE FROM proxied_copies WHERE worker_id = ?", (worker_id,))


# --- One-time enrollment tokens (app/enrollment.py) ---

_TOKEN_COLUMNS = "id, name, upgrade_mode, created_by, created_at, expires_at, used_at, client_id, revoked_at"


async def create_enrollment_token(
    token_hash: str, name: str, upgrade_mode: str, created_by: int | None, ttl_seconds: int, max_live: int
) -> dict[str, Any] | None:
    """Store a new token's hash. None when ``max_live`` unused tokens are already live.

    The count and the insert share one write lock, so two owners clicking at
    once cannot both pass a count of ``max_live - 1``.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT COUNT(*) FROM enrollment_tokens "
                "WHERE used_at IS NULL AND revoked_at IS NULL AND expires_at > datetime('now')"
            )
            (live,) = await cursor.fetchone()
            if live >= max_live:
                await db.rollback()
                return None
            cursor = await db.execute(
                "INSERT INTO enrollment_tokens (token_hash, name, upgrade_mode, created_by, expires_at) "
                "VALUES (?, ?, ?, ?, datetime('now', ?))",
                (token_hash, name, upgrade_mode, created_by, f"+{int(ttl_seconds)} seconds"),
            )
            token_id = cursor.lastrowid
            cursor = await db.execute(f"SELECT {_TOKEN_COLUMNS} FROM enrollment_tokens WHERE id = ?", (token_id,))
            row = dict(await cursor.fetchone())
            await db.commit()
            return row
        except BaseException:
            await db.rollback()
            raise


async def list_enrollment_tokens(limit: int = 50) -> list[dict[str, Any]]:
    """The newest tokens, without their hashes."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"SELECT {_TOKEN_COLUMNS} FROM enrollment_tokens ORDER BY id DESC LIMIT ?", (int(limit),)
        )
        return [dict(row) for row in await cursor.fetchall()]
    finally:
        await db.close()


async def get_enrollment_token(token_id: int) -> dict[str, Any] | None:
    db = await _get_db()
    try:
        cursor = await db.execute(f"SELECT {_TOKEN_COLUMNS} FROM enrollment_tokens WHERE id = ?", (token_id,))
        row = await cursor.fetchone()
        return dict(row) if row else None
    finally:
        await db.close()


async def revoke_enrollment_token(token_id: int) -> bool:
    """Revoke a token nobody has claimed. False when it was claimed or revoked already."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "UPDATE enrollment_tokens SET revoked_at = datetime('now') "
            "WHERE id = ? AND used_at IS NULL AND revoked_at IS NULL",
            (token_id,),
        )
        await db.commit()
        return bool(cursor.rowcount)
    finally:
        await db.close()


async def shared_key_may_sign(worker_id: int, client_id: str) -> bool:
    """Whether the dashboard may sign a call to this worker with the shared key.

    Only while this very row exists and no token enrolled its client id. One
    query, so a removal (which unbinds the token and deletes the row together)
    is seen whole: a command that read the worker before it was removed is
    refused, not sent with the shared key.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT EXISTS (SELECT 1 FROM workers WHERE id = ? AND client_id = ?) "
            "AND NOT EXISTS (SELECT 1 FROM enrollment_tokens WHERE client_id = ?)",
            (worker_id, client_id, client_id),
        )
        row = await cursor.fetchone()
        return bool(row and row[0])
    finally:
        await db.close()


async def worker_enrolled_by_token(client_id: str) -> bool:
    """Whether a token, not the shared key, enrolled this client id."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT 1 FROM enrollment_tokens WHERE client_id = ? LIMIT 1", (client_id,))
        return await cursor.fetchone() is not None
    finally:
        await db.close()


async def claim_enrollment_token(
    token_hash: str, client_id: str, name: str, new_key: str, window_seconds: int
) -> tuple[str, bool, int] | None:
    """Enrol ``client_id`` with a token. Returns (key to deliver, first claim, worker row id) or None.

    A first claim needs a token that is unused, unrevoked and unexpired, and a
    client id with no worker row. In one transaction it binds the token to the
    id, creates the row with ``new_key`` (encrypted, unconfirmed) and writes the
    worker's upgrade mode from the token.

    A later heartbeat with the same token and the same id gets the same key back
    while that key is unconfirmed and inside ``window_seconds`` of being issued,
    even after the token's hour: a reply lost on the way must not lock the new
    server out. Any other case is None.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT id, upgrade_mode, used_at, client_id, revoked_at, "
                "expires_at > datetime('now') AS live FROM enrollment_tokens WHERE token_hash = ?",
                (token_hash,),
            )
            token = await cursor.fetchone()
            if token is None or token["revoked_at"] is not None:
                await db.rollback()
                return None
            cursor = await db.execute(
                "SELECT id, api_key_enc, key_confirmed, "
                "key_issued_at > datetime('now', ?) AS in_window FROM workers WHERE client_id = ?",
                (f"-{int(window_seconds)} seconds", client_id),
            )
            worker = await cursor.fetchone()
            if token["used_at"] is not None:
                await db.rollback()
                if token["client_id"] != client_id or worker is None or not worker["api_key_enc"]:
                    return None
                if worker["key_confirmed"] or not worker["in_window"]:
                    return None
                key = decrypt_value(worker["api_key_enc"])
                return (key, False, worker["id"]) if key else None
            if not token["live"] or worker is not None:
                await db.rollback()
                return None
            cursor = await db.execute(
                "INSERT INTO workers (client_id, name, api_key_enc, key_confirmed, key_issued_at, "
                "status, last_heartbeat) VALUES (?, ?, ?, 0, datetime('now'), 'online', datetime('now'))",
                (client_id, name, encrypt_value(new_key)),
            )
            worker_id = cursor.lastrowid
            await db.execute(
                "UPDATE enrollment_tokens SET used_at = datetime('now'), client_id = ? WHERE id = ?",
                (client_id, token["id"]),
            )
            await db.execute(
                "INSERT OR REPLACE INTO config (key, value, updated_at) VALUES (?, ?, datetime('now'))",
                (f"worker_{client_id}_upgrade_mode", token["upgrade_mode"]),
            )
            await db.commit()
            return new_key, True, worker_id
        except BaseException:
            await db.rollback()
            raise


# --- Per-worker fleet keys ---
#
# The UI must both VERIFY inbound heartbeats from a worker and, for the full
# cutover, AUTHENTICATE outbound calls TO that worker — so it needs the key
# itself, not just a one-way hash. Keys are therefore stored encrypted at rest
# (Fernet, the same at-rest protection as service credentials) and decrypted on
# demand for comparison and for outbound Authorization headers.


async def set_worker_key(client_id: str, key: str, *, row_id: int | None = None) -> bool:
    """Store a worker's per-worker key (encrypted), unconfirmed until the worker
    proves it holds the key by using it on a later heartbeat.

    With ``row_id``, only that row takes the key. Returns whether a row did.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "UPDATE workers SET api_key_enc = ?, key_confirmed = 0, key_issued_at = datetime('now') "
            "WHERE client_id = ?" + ("" if row_id is None else " AND id = ?"),
            (encrypt_value(key), client_id) + (() if row_id is None else (row_id,)),
        )
        await db.commit()
        if not cursor.rowcount:
            # The worker row must exist first (upsert runs before this); a missing
            # row would silently drop the key and lock the worker out.
            _logger.warning("set_worker_key: no worker row for client_id=%s", client_id)
        return bool(cursor.rowcount)
    finally:
        await db.close()


async def confirm_worker_key(client_id: str, *, row_id: int | None = None) -> None:
    """Mark a worker's key confirmed — it has authenticated with its own key, so the
    shared bootstrap key is refused from now on (the cutover finalizes).

    With ``row_id``, only that row: the one whose key the worker presented."""
    db = await _get_db()
    try:
        await db.execute(
            "UPDATE workers SET key_confirmed = 1 WHERE client_id = ?" + ("" if row_id is None else " AND id = ?"),
            (client_id,) + (() if row_id is None else (row_id,)),
        )
        await db.commit()
    finally:
        await db.close()


async def get_worker_key(client_id: str) -> str | None:
    """Return a worker's per-worker key (decrypted), or None if not yet enrolled."""
    key, _ = await get_worker_key_state(client_id)
    return key


async def get_worker_key_state(client_id: str) -> tuple[str | None, bool]:
    """Return (key, confirmed) for a worker: the decrypted per-worker key (or None
    if unenrolled, or if the stored key can no longer be decrypted) and whether the
    worker has confirmed it by using it."""
    _, key, confirmed = await get_worker_auth_state(client_id)
    return key, confirmed


async def get_worker_auth_state(client_id: str) -> tuple[int | None, str | None, bool]:
    """``get_worker_key_state`` with the id of the row it read, or None for no row.

    The heartbeat writes to that row only. A row removed and enrolled again
    under the same client id while the heartbeat runs is another worker, and
    takes neither this heartbeat's data nor its key confirmation.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, api_key_enc, key_confirmed FROM workers WHERE client_id = ?",
            (client_id,),
        )
        row = await cursor.fetchone()
        if not row:
            return None, None, False
        enc = row["api_key_enc"]
        if not enc:
            return row["id"], None, bool(row["key_confirmed"])
        key = decrypt_value(enc)
        if not key:
            # decrypt_value() returns "" (after logging its own warning) when the
            # CREDENTIAL-ENCRYPTION key can't decrypt this value -- the Fernet key
            # at CASHPILOT_ENCRYPTION_KEY / /data/.fernet_key was rotated, or /data
            # was restored without it. NOT CASHPILOT_SECRET_KEY, which only signs
            # sessions: this message used to name that one, sending the operator
            # after the wrong variable while their whole fleet sat offline.
            #
            # A real per-worker key is always a secrets.token_urlsafe(32) string
            # and can never legitimately be empty, so "" here unambiguously means
            # "undecryptable", not "empty key". Report it as NOT enrolled (None)
            # rather than as a real key that can never match.
            _logger.error(
                "Worker '%s' per-worker key cannot be decrypted. The credential-encryption key "
                "(CASHPILOT_ENCRYPTION_KEY / %s) is not the one it was encrypted with -- this is "
                "NOT CASHPILOT_SECRET_KEY, which only signs sessions. Restore the original key to "
                "recover every stored credential. Until then this worker is treated as unenrolled; "
                "it keeps sending the key it persisted and will 401 for roughly %d heartbeats "
                "before discarding it and re-enrolling on its own. To fix it now, delete "
                "/data/.worker_key on that host and restart its container. If a one-time token "
                "enrolled it, that fix fails: remove it on the fleet page and add it again with a "
                "new token.",
                client_id,
                _FERNET_KEY_FILE,
                _WORKER_KEY_DISCARD_AFTER,
            )
            return row["id"], None, False
        return row["id"], key, bool(row["key_confirmed"])
    finally:
        await db.close()


async def get_worker_key_issued_at(client_id: str) -> str | None:
    """When this worker's per-worker key was minted, or None if not recorded.

    Separate from ``get_worker_key_state`` rather than widening its tuple: that
    function is called on every heartbeat and its 2-tuple contract is relied on
    in several places, while this is only needed on the one branch that decides
    whether the shared key may still be honoured.

    None means UNKNOWN — a row written before this column existed and missed by
    the migration's backfill. Callers must not read it as "long ago"; unknown is
    not expired.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT key_issued_at FROM workers WHERE client_id = ?", (client_id,))
        row = await cursor.fetchone()
        return row["key_issued_at"] if row else None
    finally:
        await db.close()


# --- Health Events ---


async def record_health_event(
    slug: str, event: str, detail: str = "", worker_id: int | None = None, instance: int | None = None
) -> None:
    """Record a health event (start, stop, restart, crash, check_ok), with the worker and copy it concerns."""
    db = await _get_db()
    try:
        await db.execute(
            "INSERT INTO health_events (slug, event, detail, worker_id, instance) VALUES (?, ?, ?, ?, ?)",
            (slug, event, detail, worker_id, instance),
        )
        await db.commit()
    finally:
        _forget_health_scores()
        await db.close()


async def get_last_lifecycle_event(slug: str, worker_id: int | None, instance: int = 1) -> tuple[str, str] | None:
    """The latest start/stop/restart/remove CashPilot recorded for one copy of ``slug``, with its UTC time.

    Answers "did the user stop this from CashPilot?" for the container-down
    alert. Per worker and copy: a start of the same service on another box, or
    a stop of another copy, says nothing about this one. An action on every
    copy (a deploy, a removal) counts for each, and a row from before the
    worker was recorded counts for every worker. Scoped to one slug so the slug index does the work; the table holds
    a check event per service every five minutes.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT event, created_at FROM health_events "
            "WHERE slug = ? AND event IN ('start', 'stop', 'restart', 'remove') "
            "AND (worker_id = ? OR worker_id IS NULL) AND (instance = ? OR instance IS NULL) "
            "ORDER BY id DESC LIMIT 1",
            (slug, worker_id, instance),
        )
        row = await cursor.fetchone()
        return (row["event"], row["created_at"]) if row else None
    finally:
        await db.close()


async def record_health_events(events: list[tuple[str, str, str]]) -> None:
    """Record many health events in ONE transaction/commit.

    The health-check cycle writes one event per deployed service; committing each
    separately fsync'd the WAL up to ~49 times per cycle. One executemany + one commit
    collapses that to a single write — the dominant fix for that path's I/O.
    """
    if not events:
        return
    db = await _get_db()
    try:
        await db.executemany(
            "INSERT INTO health_events (slug, event, detail) VALUES (?, ?, ?)",
            events,
        )
        await db.commit()
    finally:
        _forget_health_scores()
        await db.close()


# How long a subject stays quiet after alerting. A collector broken for a week must
# not notify every hour: the first failure is news, the 168th is noise.
ALERT_COOLDOWN_HOURS = 24


# A service can be "running" and earning nothing at all - the container is up,
# the collector authenticates, and the balance simply never moves. That gap
# between running and earning is invisible in every other view, because
# everything it touches looks healthy.
#
# The bar is set by the service's OWN rhythm, so one quiet day never reads as a
# fault: a balance must have stood still for longer than three times the
# service's usual gap between increases, and never less than three days.
FLATLINE_MIN_DAYS = 3
FLATLINE_GAP_FACTOR = 3
# How far back the usual gap is measured.
FLATLINE_GAP_WINDOW_DAYS = 30
# How long a service with no increase yet gets before it is mentioned, unless
# its catalog entry says it is slower to start (collector.quiet_days).
FLATLINE_NEW_SERVICE_DAYS = 7


def _days_between(earlier: str, later: str) -> int:
    return (datetime.fromisoformat(later) - datetime.fromisoformat(earlier)).days


def quiet_verdict(
    readings: Sequence[tuple[str, str, float, str]],
    today: str,
    *,
    quiet_days: int | None = None,
    first_deployed: str | None = None,
) -> dict[str, Any] | None:
    """Whether one platform's balance has been still for longer than its own rhythm.

    ``readings`` are ``(source, date, balance, currency)`` rows in date order.
    Only GROWTH counts as earning: a payout makes a balance drop, and a drop is
    neither an increase that resets the clock nor a sign that anything is wrong.
    Each source is its own series, because two machines sampling one account
    interleave into deltas that mean nothing.

    Returns None when the platform is earning, still inside its grace period,
    or has no reading today (a failing collector stops writing rows, and its old
    unchanged ones must not read as a flatline).
    """
    if not readings or max(r[1] for r in readings) < today:
        return None
    increases: set[str] = set()
    previous: dict[str, tuple[float, str]] = {}
    for source, day, balance, currency in readings:
        before = previous.get(source)
        if before is not None and before[1] == currency and balance > before[0]:
            increases.add(day)
        previous[source] = (balance, currency)
    floor = max(FLATLINE_MIN_DAYS, int(quiet_days or 0))

    if not increases:
        # Counted from whichever is LATER: the deploy, or the first reading. A
        # service whose collector only started today has not been watched for
        # the months since an old deploy, and must not be judged on them.
        start = max((first_deployed or "")[:10], readings[0][1][:10])
        grace = int(quiet_days or FLATLINE_NEW_SERVICE_DAYS)
        days = _days_between(start, today)
        if days <= grace:
            return None
        return {"days_flat": days, "last_increase": None, "since": start, "usual_gap_days": None}

    ordered = sorted(increases)
    window_start = (datetime.fromisoformat(today) - timedelta(days=FLATLINE_GAP_WINDOW_DAYS)).strftime("%Y-%m-%d")
    recent = [d for d in ordered if d >= window_start]
    gaps = sorted(_days_between(a, b) for a, b in zip(recent, recent[1:], strict=False))
    usual_gap = gaps[len(gaps) // 2] if gaps else None
    if usual_gap is not None:
        threshold = max(floor, FLATLINE_GAP_FACTOR * usual_gap)
    else:
        # Earned before, but too rarely in the window to know its rhythm.
        threshold = max(floor, FLATLINE_NEW_SERVICE_DAYS)
    days = _days_between(ordered[-1], today)
    if days <= threshold:
        return None
    return {"days_flat": days, "last_increase": ordered[-1], "since": ordered[-1], "usual_gap_days": usual_gap}


def _days_in_spans(spans: list[tuple[int, int]]) -> int:
    """How many days the half-open day spans cover together, each day once."""
    days, end = 0, None
    for first, last in sorted(spans):
        if end is not None and first < end:
            first = end
        if last > first:
            days += last - first
            end = last
    return days


async def get_earned_by_platform(
    days: int = 30, measured: set[str] | None = None, covered_days: dict[str, int] | None = None
) -> dict[str, float]:
    """USD earned per platform over the trailing window.

    Deliberately NOT the latest balance. A balance is a running total; charging
    a window's electricity against it would subtract 30 days of cost from a
    lifetime of earnings and produce a number that means nothing.

    Deltas are clamped per platform before summing, the same rule the dashboard
    uses (CashPilot-glc): a payout drops a balance, and an unclamped drop would
    read as negative earnings and understate what the service actually paid.

    The delta is taken in the NATIVE currency and only then priced. Converting
    each cumulative balance to USD first and subtracting afterwards would let a
    rate move alone move the earnings figure: 100 MYST at $0.50 followed by 110
    MYST at $0.40 subtracts to a loss and clamps to zero, hiding 10 MYST that
    really was earned, while an unchanged balance at a risen rate invents
    earnings out of nothing.

    ``covered_days`` receives, per platform, how many days the counted deltas
    span: only the intervals between two priced readings of one series, merged
    across series. An unpriced reading drops its baseline, so the days around it
    earn nothing here and are not counted as covered either. Anything compared
    with this sum must use these days, never the first-to-last reading span.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"SELECT * FROM ({_ACCRUAL}) WHERE date >= date('now', ?) ORDER BY date, platform, series",
            (f"-{max(1, int(days))} days",),
        )
        earned: dict[str, float] = {}
        spans: dict[str, list[tuple[int, int]]] = {}
        steps = _EarnedSteps()
        for row in await cursor.fetchall():
            platform = row["platform"]
            earned.setdefault(platform, 0.0)
            step = steps.feed(row)
            if step is None or step.rate is None:
                continue
            earned[platform] += step.amount * step.rate
            if measured is not None:
                measured.add(platform)
            if covered_days is not None:
                first = datetime.fromisoformat(step.since).toordinal()
                last = datetime.fromisoformat(step.date).toordinal()
                spans.setdefault(platform, []).append((first, last))
        unpriced = steps.unpriced
        _report_unpriced(f"per-platform:{days}", unpriced, f"the {days}-day per-platform totals")
        if covered_days is not None:
            covered_days.update({platform: _days_in_spans(found) for platform, found in spans.items()})
        return earned
    finally:
        await db.close()


async def get_flatlined_services(
    quiet_days: Mapping[str, int] | None = None,
    first_deployed: Mapping[str, str] | None = None,
) -> list[dict[str, Any]]:
    """Platforms whose balance has stopped growing for longer than their own rhythm.

    The rule is :func:`quiet_verdict`. ``quiet_days`` carries each catalog
    entry's ``collector.quiet_days`` and ``first_deployed`` each deployment's
    date; both are passed in because this module does not read the catalog.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"""
            SELECT platform, series AS source, date, balance, currency
            FROM ({_ACCRUAL})
            -- Only platforms that recorded a reading TODAY: see quiet_verdict.
            WHERE platform IN (SELECT platform FROM earnings WHERE date >= date('now'))
            ORDER BY platform, date, source
            """
        )
        rows = await cursor.fetchall()
    finally:
        await db.close()

    by_platform: dict[str, list[tuple[str, str, float, str]]] = {}
    for row in rows:
        by_platform.setdefault(row["platform"], []).append(
            (row["source"] or "server", row["date"], float(row["balance"] or 0.0), (row["currency"] or "USD").upper())
        )
    today = datetime.now(UTC).strftime("%Y-%m-%d")
    flat: list[dict[str, Any]] = []
    for platform, readings in by_platform.items():
        verdict = quiet_verdict(
            readings,
            today,
            quiet_days=(quiet_days or {}).get(platform),
            first_deployed=(first_deployed or {}).get(platform),
        )
        if verdict is None:
            continue
        latest = readings[-1]
        flat.append(
            {
                "platform": platform,
                **verdict,
                "balance": latest[2],
                "currency": latest[3],
                "last_recorded": latest[1],
            }
        )
    return flat


#: Alert kinds whose row carries ``push_pending`` until the caller acknowledges
#: the push (acknowledge_alert_push): while a row of one is in its cooldown, a
#: retry gets its id back instead of a dedupe. "claim": the auto-claim job
#: (app/routers/claims.py, _notify) acknowledges once a push went out, so a row
#: a failed push could not delete never silences the retry.
PUSH_PENDING_KINDS = frozenset({"account_disabled", "claim"})


async def record_alert(
    kind: str,
    subject: str,
    message: str,
    *,
    category: str | None = None,
    refused_at: datetime | None = None,
    account_evidence: dict[str, Any] | None = None,
    cooldown_hours: int = ALERT_COOLDOWN_HOURS,
) -> int | None:
    """Persist an alert and return its id when the caller should notify.

    The id is the delivery task's ownership token: a push that fails and wants
    to un-dedupe must delete THAT row and no other, because a recovery and a
    fresh failure can insert a newer row while the push was in flight —
    clearing by (kind, subject) would take the newer row's dedupe with it.
    Deduped calls return None. Account-disabled evidence survives failed
    delivery and returns the same id for retry until acknowledged; so does a
    claim push whose row a failed delivery could not delete (PUSH_PENDING_KINDS). The last
    known log refusal time belongs to the alert row so clearing the alert
    also clears its evidence.

    Suppression is by TIME WINDOW per kind+subject, not by message equality. Message
    equality alone is not enough: several collectors alternate between two error
    strings for the same underlying fault (grass flips between an expired-token error
    and a Cloudflare rate-limit depending on which request tripped first), so a
    "changed message means new" rule would notify every single hour and grow the
    table without bound — exactly what this is meant to prevent.

    Nothing is stored while a subject is in cooldown, which keeps the table bounded.
    Call ``clear_alerts`` when a subject recovers so the next failure alerts again
    immediately instead of waiting out the window.
    """
    # A closed enum, enforced at the boundary: `error` is carefully redacted
    # on the line next to this call, and a future collector setting
    # error_kind=str(exc) must not smuggle unredacted exception text (which
    # for several providers IS the credential) into a durable, any-role table.
    allowed_categories = ("collector", "log") if kind == "account_disabled" else ("auth", "transient", "shape")
    if category is not None and category not in allowed_categories:
        category = None
    log_refusal = refused_at.isoformat() if kind == "account_disabled" and refused_at else None
    evidence = json.dumps(account_evidence) if kind == "account_disabled" and account_evidence is not None else None
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, push_pending FROM alerts WHERE kind = ? AND subject = ? AND created_at > datetime('now', ?) "
            "ORDER BY id DESC LIMIT 1",
            (kind, subject, f"-{int(cooldown_hours)} hours"),
        )
        if (row := await cursor.fetchone()) is not None:
            # Refresh what the stored row SAYS while keeping the push
            # suppressed. Without this the first category of a failure window
            # is pinned for 24h: grass alternates between an expired-token
            # error (auth) and a Cloudflare rate-limit (transient) with no
            # success in between, so a restart could restore "transient" for a
            # dead credential — rendered muted, with no fix button, as a blip
            # that will never actually heal.
            await db.execute(
                """
                UPDATE alerts SET category = ?, message = ?, refused_at = ?, account_evidence = ?,
                    created_at = CASE
                        WHEN kind = 'account_disabled' AND category IS NOT ? AND ? = 'collector'
                        THEN strftime('%Y-%m-%d %H:%M:%f', 'now')
                        ELSE created_at END
                WHERE id = ?
                """,
                (category, message, log_refusal, evidence, category, category, row["id"]),
            )
            await db.commit()
            return row["id"] if row["push_pending"] else None
        cursor = await db.execute(
            """
            INSERT INTO alerts (kind, subject, message, category, push_pending, refused_at, account_evidence, created_at)
            VALUES (?, ?, ?, ?, ?, ?, ?, CASE WHEN ? = 'account_disabled'
                THEN strftime('%Y-%m-%d %H:%M:%f', 'now') ELSE datetime('now') END)
            """,
            (kind, subject, message, category, int(kind in PUSH_PENDING_KINDS), log_refusal, evidence, kind),
        )
        await db.commit()
        return cursor.lastrowid
    finally:
        await db.close()


async def alert_push_pending(alert_id: int) -> bool:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT 1 FROM alerts WHERE id = ? AND push_pending = 1", (alert_id,))
        return await cursor.fetchone() is not None
    finally:
        await db.close()


async def acknowledge_alert_push(alert_id: int) -> None:
    """Complete the push while keeping the evidence row available after restart."""
    db = await _get_db()
    try:
        await db.execute("UPDATE alerts SET push_pending = 0 WHERE id = ?", (alert_id,))
        await db.commit()
    finally:
        await db.close()


async def delete_alert(alert_id: int) -> bool:
    """Delete exactly one alert row by id; True when a row was deleted.

    The ownership-token counterpart to record_alert's returned id: a failed
    delivery un-dedupes only the row it created.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("DELETE FROM alerts WHERE id = ?", (alert_id,))
        await db.commit()
        return cursor.rowcount == 1
    finally:
        await db.close()


async def list_alerts(limit: int = 50) -> list[dict[str, Any]]:
    """Return the most recent alerts, newest first."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT kind, subject, message, category, refused_at, account_evidence, created_at "
            "FROM alerts ORDER BY id DESC LIMIT ?",
            (limit,),
        )
        return [dict(row) for row in await cursor.fetchall()]
    finally:
        await db.close()


async def get_alert_subjects(kind: str) -> set[str]:
    """Subjects currently holding a stored alert of this kind."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT DISTINCT subject FROM alerts WHERE kind = ?", (kind,))
        return {row["subject"] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def get_alert_first_times(kind: str) -> dict[str, str]:
    """When each subject holding a stored alert of this kind was first alerted (UTC, SQLite format)."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT subject, MIN(created_at) AS first_at FROM alerts WHERE kind = ? GROUP BY subject", (kind,)
        )
        return {row["subject"]: row["first_at"] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def clear_alerts(kind: str | None = None, subject: str | None = None) -> None:
    """Drop stored alerts (all, one kind, or one subject within a kind).

    Called when a subject recovers, so that if it breaks again later the failure
    counts as new and notifies again instead of being deduped into silence.
    """
    clauses, params = [], []
    if kind is not None:
        clauses.append("kind = ?")
        params.append(kind)
    if subject is not None:
        clauses.append("subject = ?")
        params.append(subject)
    where = f" WHERE {' AND '.join(clauses)}" if clauses else ""
    db = await _get_db()
    try:
        await db.execute(f"DELETE FROM alerts{where}", tuple(params))  # noqa: S608 - clauses are literals
        await db.commit()
    finally:
        await db.close()


#: get_health_scores results by (database path, days), with the monotonic time
#: they were computed. The query groups every health_events row in the window
#: (about 570,000 rows at the 95-day retention with 20 services), so on a slow
#: box it holds the shared connection for a second or more. The rows change
#: only when a health event is written, and every writer here clears this.
_health_scores_cache: dict[tuple[str, int], tuple[float, list[dict[str, Any]]]] = {}
#: The window slides with the clock even when nothing is written: recompute
#: at most this often. The health check writes every 5 minutes anyway.
HEALTH_SCORES_TTL = 300.0


#: Bumped by every clear. A compute stores its result only if no write
#: cleared the cache while it ran, or it would cache the rows from before.
_health_scores_gen = 0


def _forget_health_scores() -> None:
    global _health_scores_gen
    _health_scores_gen += 1
    _health_scores_cache.clear()


async def get_health_scores(days: int = 7) -> list[dict[str, Any]]:
    """Compute health score per service over the last N days.

    Score formula (0-100):
    - Start at 100
    - -5 per restart
    - -20 per crash
    - Uptime ratio bonus: (running_checks / total_checks) * weight

    Cached per ``days`` until a health event is written or HEALTH_SCORES_TTL
    passes; callers get their own copy of the list.
    """
    key = (str(DB_PATH), days)
    hit = _health_scores_cache.get(key)
    if hit is not None and time.monotonic() - hit[0] < HEALTH_SCORES_TTL:
        return [dict(r) for r in hit[1]]
    gen = _health_scores_gen
    results = await _compute_health_scores(days)
    if gen == _health_scores_gen:
        _health_scores_cache[key] = (time.monotonic(), results)
    return [dict(r) for r in results]


async def _compute_health_scores(days: int) -> list[dict[str, Any]]:
    db = await _get_db()
    try:
        cutoff = f"-{days} days"
        cursor = await db.execute(
            """
            SELECT
                slug,
                COUNT(*) as total_events,
                SUM(CASE WHEN event = 'restart' THEN 1 ELSE 0 END) as restarts,
                SUM(CASE WHEN event = 'crash' THEN 1 ELSE 0 END) as crashes,
                SUM(CASE WHEN event = 'stop' THEN 1 ELSE 0 END) as stops,
                SUM(CASE WHEN event = 'check_ok' THEN 1 ELSE 0 END) as ok_checks,
                SUM(CASE WHEN event IN ('check_ok', 'check_down') THEN 1 ELSE 0 END) as total_checks,
                MIN(created_at) as first_event,
                MAX(created_at) as last_event
            FROM health_events
            WHERE created_at >= datetime('now', ?)
            GROUP BY slug
            ORDER BY slug
            """,
            (cutoff,),
        )
        rows = await cursor.fetchall()
        results = []
        for row in rows:
            r = dict(row)
            score = 100.0
            score -= r["restarts"] * 5
            score -= r["crashes"] * 20
            score -= r["stops"] * 2

            # Uptime ratio
            if r["total_checks"] > 0:
                uptime_ratio = r["ok_checks"] / r["total_checks"]
                score = score * 0.4 + uptime_ratio * 100 * 0.6
            score = max(0.0, min(100.0, score))

            results.append(
                {
                    "slug": r["slug"],
                    "score": round(score, 1),
                    "restarts": r["restarts"],
                    "crashes": r["crashes"],
                    "stops": r["stops"],
                    "uptime_checks": r["ok_checks"],
                    "total_checks": r["total_checks"],
                    "uptime_pct": round(r["ok_checks"] / r["total_checks"] * 100, 1) if r["total_checks"] > 0 else None,
                }
            )
        return results
    finally:
        await db.close()


# --- Resource usage per server and container (app/usage.py) ---

# The panel reads 30 days; a few more so the oldest hour is never half-trimmed.
USAGE_RETENTION_DAYS = 35


async def record_usage(worker_id: int, containers: list[dict[str, Any]], now: float | None = None) -> None:
    """Fold one heartbeat's container readings into this hour's usage rows."""
    now = time.time() if now is None else now
    hour = int(now // 3600) * 3600
    # Own connection and BEGIN IMMEDIATE: reading the baselines, adding the
    # deltas and storing the new baselines must be one step. On the shared
    # connection a failure halfway left the rows in an open transaction that
    # another task's commit would save without the new baselines, and the next
    # heartbeat then counted the same traffic again.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT container_id, rx_bytes, tx_bytes, seen_at FROM usage_counters WHERE worker_id = ?",
                (worker_id,),
            )
            baselines = {
                r["container_id"]: (r["rx_bytes"], r["tx_bytes"], r["seen_at"]) for r in await cursor.fetchall()
            }
            samples = usage.samples_from_heartbeat(containers, baselines, now)
            for name, s in samples.items():
                await db.execute(
                    """
                    INSERT INTO usage_hourly (worker_id, container, hour, slug, beats, cpu_sum, cpu_n, mem_sum,
                                              mem_n, rx_bytes, tx_bytes, net_seconds, no_counters, traffic_lost)
                    VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    ON CONFLICT(worker_id, container, hour) DO UPDATE SET
                        slug = excluded.slug,
                        beats = beats + 1,
                        cpu_sum = cpu_sum + excluded.cpu_sum,
                        cpu_n = cpu_n + excluded.cpu_n,
                        mem_sum = mem_sum + excluded.mem_sum,
                        mem_n = mem_n + excluded.mem_n,
                        rx_bytes = CASE WHEN excluded.rx_bytes IS NULL THEN rx_bytes
                                        ELSE COALESCE(rx_bytes, 0) + excluded.rx_bytes END,
                        tx_bytes = CASE WHEN excluded.tx_bytes IS NULL THEN tx_bytes
                                        ELSE COALESCE(tx_bytes, 0) + excluded.tx_bytes END,
                        net_seconds = net_seconds + excluded.net_seconds,
                        no_counters = no_counters + excluded.no_counters,
                        traffic_lost = traffic_lost + excluded.traffic_lost
                    """,
                    (
                        worker_id,
                        name,
                        hour,
                        s.slug,
                        s.cpu_percent or 0.0,
                        0 if s.cpu_percent is None else 1,
                        s.memory_mb or 0.0,
                        0 if s.memory_mb is None else 1,
                        s.rx_bytes,
                        s.tx_bytes,
                        s.net_seconds or 0.0,
                        1 if s.no_counters else 0,
                        1 if s.traffic_lost else 0,
                    ),
                )
                if s.counters is not None and s.container_id:
                    await db.execute(
                        """
                        INSERT INTO usage_counters (worker_id, container_id, rx_bytes, tx_bytes, seen_at)
                        VALUES (?, ?, ?, ?, ?)
                        ON CONFLICT(worker_id, container_id) DO UPDATE SET
                            rx_bytes = excluded.rx_bytes, tx_bytes = excluded.tx_bytes, seen_at = excluded.seen_at
                        """,
                        (worker_id, s.container_id, s.counters[0], s.counters[1], now),
                    )
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def get_usage_hourly(since_hour: int, worker_id: int | None = None) -> list[dict[str, Any]]:
    """Hourly usage rows from ``since_hour`` (epoch seconds) on, oldest first."""
    db = await _get_db()
    try:
        if worker_id is None:
            cursor = await db.execute(
                "SELECT * FROM usage_hourly WHERE hour >= ? ORDER BY worker_id, container, hour",
                (since_hour,),
            )
        else:
            cursor = await db.execute(
                "SELECT * FROM usage_hourly WHERE hour >= ? AND worker_id = ? ORDER BY container, hour",
                (since_hour, worker_id),
            )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


# --- Activity per container (app/activity.py, app/activity_ui.py) ---

#: Samples and hourly aggregates: as long as the usage history beside them.
ACTIVITY_RETENTION_DAYS = 35
#: Rows holding a remote address. Other people's traffic, so one day only.
ACTIVITY_RAW_SECONDS = 86400


def _activity_hour(window_end: int) -> int:
    """The hour a window belongs to: a window ending on the hour is the hour before."""
    return (int(window_end) - 1) // 3600 * 3600


async def _activity_connect() -> aiosqlite.Connection:
    """An own connection for Activity writes and purges, zeroing what it deletes.

    secure_delete overwrites deleted rows on disk, so a purged address does not
    linger in a free page until the next VACUUM.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    # timeout= is SQLite's busy timeout: BEGIN IMMEDIATE waits up to 30 s for
    # the write lock. A busy_timeout PRAGMA here would silently replace it.
    db = await aiosqlite.connect(str(DB_PATH), timeout=30)
    db.row_factory = aiosqlite.Row
    await db.execute("PRAGMA secure_delete=ON")
    return db


async def _activity_still_wanted(db: aiosqlite.Connection, worker_id: int, flag_keys: tuple[str, ...]) -> bool:
    """Inside the write lock: the worker still exists and its switch is still on.

    The flag keys are read in order and the first non-empty value decides, as
    activity_ui.enabled does.
    """
    cursor = await db.execute("SELECT 1 FROM workers WHERE id = ?", (worker_id,))
    if not await cursor.fetchone():
        return False
    for key in flag_keys:
        cursor = await db.execute("SELECT value FROM config WHERE key = ?", (key,))
        row = await cursor.fetchone()
        value = str(row[0] if row else "").strip()
        if value:
            return value.lower() in _TRUTHY
    return False


async def record_activity(
    worker_id: int,
    window: dict[str, Any],
    geo: Mapping[str, tuple[str, str]] | None = None,
    now: float | None = None,
    flag_keys: tuple[str, ...] | None = None,
) -> int:
    """Store one sanitised Activity window (activity_ui.sanitise). Returns samples written.

    A window already stored for a container is ignored whole, so a heartbeat
    retried after a lost reply cannot count its destinations twice. The raw
    purge runs in the same transaction, so no ingest leaves an address older
    than a day behind.

    With ``flag_keys``, the worker row and its switch are read again inside the
    write lock and nothing is stored when either is gone. Switching off or
    removing a box deletes its rows under the same lock, so a heartbeat in
    flight cannot write addresses back after that delete.
    """
    now = time.time() if now is None else now
    geo = geo or {}
    end = int(window["window_end"])
    hour = _activity_hour(end)
    written = 0
    db = await _activity_connect()
    try:
        await db.execute("BEGIN IMMEDIATE")
        try:
            if flag_keys is not None and not await _activity_still_wanted(db, worker_id, flag_keys):
                await db.rollback()
                return 0
            for s in window.get("samples") or []:
                cursor = await db.execute(
                    """
                    INSERT OR IGNORE INTO activity_samples (
                        worker_id, container, window_end, status, reason, members, network_mode, opens,
                        passive_opens, attempt_fails, resets, udp_in, udp_out, est_max, syn_sent_max, udp_bound,
                        listen_ports, remotes_total, truncated)
                    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                    """,
                    (
                        worker_id,
                        s["container"],
                        end,
                        s["status"],
                        s.get("reason") or "",
                        json.dumps(s.get("members") or []),
                        s.get("network_mode") or "",
                        s.get("opens"),
                        s.get("passive_opens"),
                        s.get("attempt_fails"),
                        s.get("resets"),
                        s.get("udp_in"),
                        s.get("udp_out"),
                        s.get("est_max"),
                        s.get("syn_sent_max"),
                        s.get("udp_bound"),
                        json.dumps(s.get("listen_ports") or []),
                        s.get("remotes_total"),
                        1 if s.get("truncated") else 0,
                    ),
                )
                if not cursor.rowcount:
                    continue
                written += 1
                dims: dict[tuple[str, str], int] = {}
                raw_rows = []
                for direction, rows in (("out", s.get("out") or []), ("in", s.get("in") or [])):
                    for d in rows:
                        asn, cc = geo.get(d["ip"], ("", "")) if d["class"] == "public" else ("", "")
                        proto = d.get("proto", "tcp")
                        raw_rows.append(
                            (
                                worker_id,
                                s["container"],
                                end,
                                direction,
                                proto,
                                d["ip"],
                                d["port"],
                                d["class"],
                                asn,
                                cc,
                                d["seen"],
                            )
                        )
                        values = [("dir", direction), ("class", d["class"])]
                        if direction == "out":
                            values.append(("port", f"{proto}/{d['port']}"))
                            # Outbound class alone: what the page's LAN mark reads.
                            values.append(("oclass", d["class"]))
                        if asn:
                            values.append(("asn", asn))
                        if cc:
                            values.append(("cc", cc))
                        for dim in values:
                            dims[dim] = dims.get(dim, 0) + int(d["seen"])
                if raw_rows:
                    await db.executemany(
                        """
                        INSERT INTO activity_dest_raw (worker_id, container, window_end, dir, proto, ip, port, class,
                                                       asn, cc, seen)
                        VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                        """,
                        raw_rows,
                    )
                if dims:
                    await db.executemany(
                        """
                        INSERT INTO activity_hourly (worker_id, container, hour, dim, value, sightings)
                        VALUES (?, ?, ?, ?, ?, ?)
                        ON CONFLICT(worker_id, container, hour, dim, value) DO UPDATE SET
                            sightings = sightings + excluded.sightings
                        """,
                        [(worker_id, s["container"], hour, dim, value, n) for (dim, value), n in dims.items()],
                    )
            await db.execute("DELETE FROM activity_dest_raw WHERE window_end < ?", (int(now) - ACTIVITY_RAW_SECONDS,))
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
    finally:
        await db.close()
    return written


async def _checkpoint(db: aiosqlite.Connection) -> bool:
    """Fold the WAL back into the file and empty it. True when a reader kept it busy.

    The WAL still holds the frames that inserted the deleted addresses until a
    checkpoint resets it. A busy result is logged; the next hourly purge tries
    again.
    """
    try:
        cursor = await db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        row = await cursor.fetchone()
    except Exception as exc:  # noqa: BLE001
        _logger.warning("Activity WAL checkpoint failed: %s", type(exc).__name__)
        return True
    busy = bool(row and row[0])
    if busy:
        _logger.warning("Activity WAL checkpoint was busy; the next purge retries it")
    return busy


async def purge_activity_raw(now: float | None = None) -> int:
    """Delete raw destinations older than a day, and every row of a removed box,
    then fold the WAL back into the file.

    delete_worker deletes a box's Activity rows after the box itself; when that
    second step fails, this sweep is what still removes them.
    """
    now = time.time() if now is None else now
    db = await _activity_connect()
    try:
        cursor = await db.execute(
            "DELETE FROM activity_dest_raw WHERE window_end < ?", (int(now) - ACTIVITY_RAW_SECONDS,)
        )
        total = cursor.rowcount or 0
        for table in ("activity_dest_raw", "activity_samples", "activity_hourly"):
            cursor = await db.execute(
                f"DELETE FROM {table} WHERE worker_id NOT IN (SELECT id FROM workers)"  # noqa: S608
            )
            total += cursor.rowcount or 0
        await db.commit()
        await _checkpoint(db)
        return total
    finally:
        await db.close()


async def delete_activity(worker_id: int, raw_only: bool = False) -> int:
    """Delete a worker's Activity rows: only the raw addresses, or everything."""
    tables = ("activity_dest_raw",) if raw_only else ("activity_dest_raw", "activity_samples", "activity_hourly")
    db = await _activity_connect()
    try:
        total = 0
        # The same write lock record_activity takes, so an ingest already past
        # its switch check finishes first and its rows go with this delete.
        await db.execute("BEGIN IMMEDIATE")
        for table in tables:
            cursor = await db.execute(f"DELETE FROM {table} WHERE worker_id = ?", (worker_id,))  # noqa: S608
            total += cursor.rowcount or 0
        await db.commit()
        await _checkpoint(db)
        return total
    finally:
        await db.close()


def _activity_filter(since: int, worker_id: int | None, container: str | None, column: str) -> tuple[str, list[Any]]:
    sql = f" WHERE {column} >= ?"
    params: list[Any] = [since]
    if worker_id is not None:
        sql += " AND worker_id = ?"
        params.append(worker_id)
    if container is not None:
        sql += " AND container = ?"
        params.append(container)
    return sql, params


async def get_activity_latest(since: int, worker_id: int | None = None) -> list[dict[str, Any]]:
    """The newest sample of every container seen since ``since``."""
    where, params = _activity_filter(since, worker_id, None, "window_end")
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"""
            SELECT s.* FROM activity_samples s
            JOIN (SELECT worker_id, container, MAX(window_end) AS last FROM activity_samples{where}
                  GROUP BY worker_id, container) t
              ON s.worker_id = t.worker_id AND s.container = t.container AND s.window_end = t.last
            ORDER BY s.worker_id, s.container
            """,  # noqa: S608 - the filter is built from literals
            tuple(params),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_activity_series(
    since: int, hourly: bool, worker_id: int | None = None, container: str | None = None
) -> list[dict[str, Any]]:
    """Opens, failures and peak established per window, or summed per hour in SQL.

    SUM over only NULLs is NULL, so an hour with no counted window stays unknown.
    """
    where, params = _activity_filter(since, worker_id, container, "window_end")
    if hourly:
        sql = (
            "SELECT worker_id, container, (window_end - 1) / 3600 * 3600 AS t, SUM(opens) AS opens, "
            f"SUM(attempt_fails) AS attempt_fails, MAX(est_max) AS est_max FROM activity_samples{where} "
            "GROUP BY worker_id, container, t ORDER BY worker_id, container, t"
        )
    else:
        sql = (
            "SELECT worker_id, container, window_end AS t, opens, attempt_fails, est_max "
            f"FROM activity_samples{where} ORDER BY worker_id, container, t"
        )
    db = await _get_db()
    try:
        cursor = await db.execute(sql, tuple(params))
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_activity_dims(
    since_hour: int, worker_id: int | None = None, container: str | None = None
) -> list[dict[str, Any]]:
    """Sightings per (worker, container, dimension, value), summed in SQL over the period."""
    where, params = _activity_filter(since_hour, worker_id, container, "hour")
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"SELECT worker_id, container, dim, value, SUM(sightings) AS sightings FROM activity_hourly{where} "
            "GROUP BY worker_id, container, dim, value",  # noqa: S608
            tuple(params),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_activity_raw(worker_id: int, container: str, now: float | None = None) -> list[dict[str, Any]]:
    """The raw destinations of one container still inside the one-day window."""
    now = time.time() if now is None else now
    db = await _get_db()
    try:
        cursor = await db.execute(
            """
            SELECT window_end, dir, proto, ip, port, class, asn, cc, seen FROM activity_dest_raw
            WHERE worker_id = ? AND container = ? AND window_end >= ?
            ORDER BY window_end DESC, seen DESC LIMIT 2000
            """,
            (worker_id, container, int(now) - ACTIVITY_RAW_SECONDS),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_activity_last_windows() -> dict[int, int]:
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT worker_id, MAX(window_end) AS last FROM activity_samples GROUP BY worker_id")
        return {r["worker_id"]: r["last"] for r in await cursor.fetchall()}
    finally:
        await db.close()


async def get_activity_opens_hourly(since_hour: int) -> list[dict[str, Any]]:
    """Connections opened per (worker, container, hour); NULL when most windows had no count."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            """
            SELECT worker_id, container, (window_end - 1) / 3600 * 3600 AS hour,
                   CASE WHEN COUNT(opens) * 2 >= COUNT(*) THEN SUM(opens) END AS opens
            FROM activity_samples WHERE window_end > ?
            GROUP BY worker_id, container, hour ORDER BY worker_id, container, hour
            """,
            (since_hour,),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


# --- Data Retention ---

RETENTION_DAYS = 400
# High-frequency uptime samples (check_ok / check_down, one per service every 5
# minutes) are the dominant source of health_events growth, yet get_health_scores
# only ever reads a bounded window. /api/health/scores caps that window at 90 days,
# so we keep samples just past that (95d) — enough that no allowed query can
# out-range its own samples, while still cutting the bulk sample rows ~76% versus
# the 400-day lifecycle-event history (start/stop/restart/crash), which we keep in
# full because those rows are rare and worth the long tail.
HEALTH_CHECK_RETENTION_DAYS = 95
_HEALTH_CHECK_EVENTS = ("check_ok", "check_down")


class RetentionRefused(Exception):
    """Deleting expired earnings would change a report. Nothing was deleted.

    Retention stays stopped until the cause is fixed, so the database keeps
    growing: callers must show this as a warning, not only log it.
    """

    def __init__(self, platform: str, figure: str, date: str = "") -> None:
        self.platform, self.figure, self.date = platform, figure, date
        where = f" on {date}" if date else ""
        super().__init__(f"retention would change the {figure} of {platform}{where}; nothing was deleted")


class _DayChanged(Exception):
    """UTC midnight passed while the purge compared the reports. Nothing was deleted."""


#: How long a purge may hold the write lock before it gives up for this run.
#: Every write waits for the purge's hold, so this bounds how long they wait.
PURGE_BUDGET_S = 60.0


class RetentionDeferred(Exception):
    """The purge did not finish: it crossed UTC midnight on both attempts, or ran
    past PURGE_BUDGET_S. Nothing was deleted; the next run tries again.

    Not a success: a warning from an earlier refusal must stay until a purge completes.
    """


def _utc_today() -> date:
    """The day the readers' date('now') means. A function so tests can move it."""
    return datetime.now(UTC).date()


#: The other figures of a provider. When a provider's last earnings row
#: expires, its node figures go in the same transaction. Its account
#: registrations (source_accounts), account rules, node sources, saved
#: collector accounts, payouts and alerts stay: a registration carries the
#: retired flag, so without it a late write would register a retired account
#: as active again, and the rules are the owner's mapping decisions, which a
#: provider that comes back still needs.
_EXPIRED_PROVIDER_ROWS = "DELETE FROM node_earnings WHERE platform IN (SELECT platform FROM temp.expired_platforms)"


#: The earnings rows retention keeps: every row of each provider that has a
#: row written inside retention. Reports read a provider's days as a chain.
#: Each day's figures compare a day with its previous winner in every series,
#: carry counters forward through linked plain readings, merge untagged
#: sources and regroup holdings by later rules. Keeping only some of an older
#: day's rows changes that day's figures, and keeping a day means keeping what
#: it is compared with. So a provider expires whole, once nothing has been
#: written for it inside retention. Its current balance then leaves the
#: totals, as a removed service's should.
_RETAINED_EARNINGS = """
    SELECT e.id FROM earnings e
    WHERE e.platform IN (SELECT platform FROM earnings WHERE created_at >= :cutoff)
"""


async def _earnings_reports(platforms: Collection[str], days: int) -> dict[tuple[str, str, str], list[Any]]:
    """What the earnings readers show for ``platforms``, by (platform, figure, day).

    Read through the readers themselves, so the retention check cannot drift
    from what people see. ``days`` reaches back to the oldest row the purge
    deletes; unwindowed readers read everything. Day is "" for a figure that
    is not per day. Runs under the purge's hold: the readers borrow the shared
    connection and so see its open transaction.
    """
    out: dict[tuple[str, str, str], list[Any]] = {}

    def put(platform: str, figure: str, day: str, value: Any) -> None:
        if platform in platforms:
            out.setdefault((platform, figure, day or ""), []).append(value)

    # get_latest_balance reads these same rows for one provider.
    for row in await get_earnings_summary():
        put(row["platform"], "current balance", "", row)
    for row in await get_earnings_per_service():
        put(row["platform"], "previous balance", "", row)
    for row in await get_earnings_history("all", limit=None):
        put(row["platform"], "balances", row["date"], row)
    measured: set[str] = set()
    covered: dict[str, int] = {}
    for platform, earned in (await get_earned_by_platform(days, measured, covered)).items():
        put(platform, "earned", "", (earned, platform in measured, covered.get(platform)))
    for row in await get_flatlined_services():
        put(row["platform"], "quiet balance", "", row)
    # The dashboard, the chart and the income export: iter_earned_steps feeds
    # the same rows to the same steps, but on a connection of its own, which
    # cannot see this transaction.
    db = await _get_db()
    try:
        cursor = await db.execute(_ACCRUAL + " ORDER BY date, platform, series")
        rows = await cursor.fetchall()
    finally:
        await db.close()
    for priced_only in (True, False):
        steps = _EarnedSteps(priced_only=priced_only)
        for row in rows:
            if (step := steps.feed(row)) is not None:
                put(step.platform, "income steps", step.date, (priced_only, step))
    for platform in sorted(platforms):
        for row in await get_balance_history(platform, days):
            put(platform, "balance history", row["date"], row)
        for row in await get_server_daily_lows(platform, days):
            put(platform, "server readings", row["date"], row)
    return out


def _first_change(
    before: dict[tuple[str, str, str], list[Any]], after: dict[tuple[str, str, str], list[Any]]
) -> tuple[str, str, str] | None:
    """The earliest (platform, figure, day) whose value differs, per-day figures first."""
    changed = [key for key in before.keys() | after.keys() if before.get(key) != after.get(key)]
    return min(changed, key=lambda k: (k[2] == "", k[2], k[0], k[1])) if changed else None


async def _purge_expired_earnings(db: _BorrowedConnection) -> int:
    """Delete expired earnings, or raise RetentionRefused. Inside the purge's transaction."""
    today = _utc_today()
    cutoff = {"cutoff": (datetime.now(UTC) - timedelta(days=RETENTION_DAYS)).strftime("%Y-%m-%d %H:%M:%S")}
    # The keep set goes into a table first, so the counts, the delete and the
    # check after it all read one fixed set.
    await db.execute("DROP TABLE IF EXISTS temp.retained_earnings")
    await db.execute("CREATE TEMP TABLE retained_earnings(id INTEGER PRIMARY KEY)")
    await db.execute(f"INSERT OR IGNORE INTO temp.retained_earnings {_RETAINED_EARNINGS}", cutoff)
    expired = "FROM earnings WHERE created_at < :cutoff AND id NOT IN (SELECT id FROM temp.retained_earnings)"
    cursor = await db.execute(f"SELECT count(*), min(date), (SELECT count(*) FROM earnings) {expired}", cutoff)
    expiring, oldest, total = await cursor.fetchone()
    if not expiring:
        await db.execute("DROP TABLE temp.retained_earnings")
        return 0
    cursor = await db.execute(
        "SELECT DISTINCT platform FROM earnings WHERE created_at >= :cutoff "
        "OR id IN (SELECT id FROM temp.retained_earnings)",
        cutoff,
    )
    platforms = {row[0] for row in await cursor.fetchall()}
    try:
        days = (today - datetime.fromisoformat(oldest).date()).days + 1
    except (TypeError, ValueError):
        days = 36500
    await db.execute("DROP TABLE IF EXISTS temp.expired_platforms")
    await db.execute(f"CREATE TEMP TABLE expired_platforms AS SELECT DISTINCT platform {expired}", cutoff)
    before = await _earnings_reports(platforms, max(days, 1))
    deleted = (await db.execute(f"DELETE {expired}", cutoff)).rowcount
    cursor = await db.execute(
        f"""SELECT (SELECT count(*) FROM earnings),
                   (SELECT count(*) {expired}),
                   (SELECT count(*) FROM temp.retained_earnings k WHERE NOT EXISTS (
                        SELECT 1 FROM earnings e WHERE e.id = k.id))""",
        cutoff,
    )
    left, still_expired, lost = await cursor.fetchone()
    if deleted != expiring or left != total - expiring or still_expired or lost:
        raise RetentionRefused("earnings", "kept rows")
    # A provider with no earnings row left expires whole: its node figures go too.
    await db.execute("DELETE FROM temp.expired_platforms WHERE platform IN (SELECT platform FROM earnings)")
    deleted += max(0, (await db.execute(_EXPIRED_PROVIDER_ROWS)).rowcount)
    if (change := _first_change(before, await _earnings_reports(platforms, max(days, 1)))) is not None:
        # The readers count days back from date('now'). Across UTC midnight
        # their windows move, which changes the reports without any loss.
        if _utc_today() != today:
            raise _DayChanged
        platform, figure, day = change
        raise RetentionRefused(platform, figure, day)
    await db.execute("DROP TABLE temp.retained_earnings")
    await db.execute("DROP TABLE temp.expired_platforms")
    return deleted


async def purge_old_data() -> int:
    """Delete data past retention. Returns rows deleted.

    Earnings and lifecycle health events are kept RETENTION_DAYS; the far more
    numerous uptime-sample events are trimmed to HEALTH_CHECK_RETENTION_DAYS.
    For earnings the unit is the provider (the platform, across all its
    sources and accounts):
    a provider keeps all its history while it has any row in the last 400 days; a provider silent for 400 days expires whole.
    Its node figures go with its last earnings row (_EXPIRED_PROVIDER_ROWS).
    Its account registrations, account rules, node sources, saved collector
    accounts, payouts and alerts stay, so a retired account stays retired and
    a provider that comes back keeps its mapping.

    Fails closed. Before it commits, it reads every earnings report for the
    providers that keep rows, over every day from the oldest deleted row to
    today, and compares them with the same reports before the delete. On any
    difference it rolls everything back, deletes nothing, and raises
    RetentionRefused. A difference that comes only from UTC midnight passing
    during the check is not a loss: the purge rolls back and runs once more,
    and raises RetentionDeferred if the second run crosses midnight too.
    It holds the shared connection throughout (_hold_shared_connection), so
    no other task's statement or commit lands in its transaction.
    """
    try:
        return await _purge_once()
    except _DayChanged:
        _logger.info("Data retention crossed UTC midnight while checking the reports; running it again")
    try:
        return await _purge_once()
    except _DayChanged:
        raise RetentionDeferred("data retention crossed UTC midnight twice; nothing was deleted") from None


async def _purge_once() -> int:
    db = await _get_db()
    try:
        async with _hold_shared_connection(db):
            # The commit stays outside the budget: once sent it cannot be taken back.
            budget = asyncio.timeout(PURGE_BUDGET_S)
            try:
                async with budget:
                    await db.execute("BEGIN IMMEDIATE")
                    deleted = await _purge_expired_earnings(db)
                    deleted += await _purge_other_expired(db)
                await db.commit()
            except BaseException:
                await _roll_back_what_is_open(db)
                if budget.expired():
                    raise RetentionDeferred(
                        f"data retention ran past its {PURGE_BUDGET_S:g} s budget; nothing was deleted"
                    ) from None
                raise
            return deleted
    finally:
        _forget_health_scores()
        await db.close()


async def _roll_back_what_is_open(db: _BorrowedConnection) -> None:
    """End the transaction a failed or cancelled holder left open, before the hold ends.

    Runs on the connection's thread after everything already sent, so it also
    ends a BEGIN that was still waiting for the lock when the task was
    cancelled. A second cancel does not stop it: the hold must not end with a
    transaction open on the shared connection.
    """
    conn = object.__getattribute__(db, "_conn")

    def roll_back() -> None:
        if conn._conn.in_transaction:
            conn._conn.rollback()

    ending = asyncio.ensure_future(conn._execute(roll_back))
    cancelled = False
    while not ending.done():
        try:
            await asyncio.shield(ending)
        except asyncio.CancelledError:
            cancelled = True
    ending.result()
    if cancelled:
        raise asyncio.CancelledError


async def _purge_other_expired(db: _BorrowedConnection) -> int:
    """Delete every other table's expired rows. Inside the purge's transaction."""
    cutoff = f"-{RETENTION_DAYS} days"
    check_cutoff = f"-{HEALTH_CHECK_RETENTION_DAYS} days"
    c2 = await db.execute(
        "DELETE FROM health_events WHERE created_at < datetime('now', ?)",
        (cutoff,),
    )
    c3 = await db.execute(
        "DELETE FROM health_events WHERE event IN ('check_ok', 'check_down') AND created_at < datetime('now', ?)",
        (check_cutoff,),
    )
    # Alerts are deduped on write so the table stays small, but a service that
    # was removed long ago should not leave its last failure sitting there forever.
    c4 = await db.execute(
        "DELETE FROM alerts WHERE created_at < datetime('now', ?)",
        (cutoff,),
    )
    c5 = await db.execute(
        "DELETE FROM usage_hourly WHERE hour < ?",
        (int(time.time()) - USAGE_RETENTION_DAYS * 86400,),
    )
    # A baseline is useless after an hour (app/usage.py); a day is plenty.
    c6 = await db.execute("DELETE FROM usage_counters WHERE seen_at < ?", (time.time() - 86400,))
    activity_cutoff = int(time.time()) - ACTIVITY_RETENTION_DAYS * 86400
    c7 = await db.execute("DELETE FROM activity_samples WHERE window_end < ?", (activity_cutoff,))
    c8 = await db.execute("DELETE FROM activity_hourly WHERE hour < ?", (activity_cutoff,))
    c9 = await db.execute("DELETE FROM audit_events WHERE created_at < datetime('now', ?)", (cutoff,))
    c10 = await db.execute(
        "DELETE FROM claim_log WHERE at < ?",
        ((datetime.now(UTC) - timedelta(days=RETENTION_DAYS)).isoformat(),),
    )
    return sum((c.rowcount or 0) for c in (c2, c3, c4, c5, c6, c7, c8, c9, c10))


async def vacuum_database() -> None:
    """Reclaim free pages left by retention deletes.

    SQLite never shrinks the file on DELETE alone, so without a periodic VACUUM the
    database keeps its high-water-mark size forever even as old rows are purged.
    Run off-peak (weekly) — VACUUM rewrites the whole file and briefly locks it, and
    the WAL is checkpointed afterwards so the freed space is actually returned to the
    filesystem.

    It runs on a connection of its own. VACUUM cannot run inside an open transaction,
    and on the shared connection another task's transaction can open between a commit
    and the VACUUM: at startup, beside retention and the first collection, it failed
    every time ("cannot VACUUM from within a transaction"). Committing first would also
    commit that other task's half-done work. A separate connection just waits for the
    write lock.
    """
    DB_DIR.mkdir(parents=True, exist_ok=True)
    # timeout= is the busy timeout; a PRAGMA cursor left open would itself block VACUUM.
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        async with db.execute("PRAGMA auto_vacuum") as cur:
            row = await cur.fetchone()
            auto_vacuum_mode = int(row[0]) if row else 0
        if auto_vacuum_mode == 2:
            # Reclaim free pages in-place without rewriting the whole DB into a
            # temp file + page cache (~100 MiB peak spike on a 66 MiB DB).
            # Step the PRAGMA cursor to completion (fetchall) and close it
            # before wal_checkpoint so all pages are freed and no lock remains.
            async with db.execute("PRAGMA incremental_vacuum") as cur:
                await cur.fetchall()
            await db.commit()
        else:
            # Legacy DB (auto_vacuum = NONE/FULL): convert once to INCREMENTAL.
            # Every subsequent run takes the in-place incremental path above.
            async with db.execute("PRAGMA cache_size = -2000"):
                pass
            async with db.execute("PRAGMA auto_vacuum = INCREMENTAL"):
                pass
            await db.execute("VACUUM")
        async with db.execute("PRAGMA wal_checkpoint(TRUNCATE)"):
            pass


# ---------------------------------------------------------------------------
# Payouts (CashPilot-1og)
# ---------------------------------------------------------------------------


async def record_probable_payout(
    platform: str,
    amount: float,
    currency: str = "USD",
    fx_rate_usd: float | None = None,
    *,
    account: PayoutAccount | None = None,
) -> int | None:
    """Record a balance drop that LOOKS like a payout, unconfirmed.

    Returns the row id, or None when an unconfirmed one is already pending for
    this platform. Without that guard every collection cycle would file another
    copy of the same drop, and the user would face a growing pile of duplicate
    prompts for one event. An account change also skips the insert.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            """
            INSERT INTO payouts (platform, amount, currency, fx_rate_usd, detected_at)
            SELECT ?, ?, ?, ?,
                CASE WHEN ? IS NULL THEN datetime('now') ELSE strftime('%Y-%m-%d %H:%M:%f', 'now') END
            WHERE (? IS NULL OR EXISTS (
                SELECT 1 FROM config WHERE key = ? AND value = ? AND updated_at IS ?
            ))
            AND NOT EXISTS (SELECT 1 FROM payouts WHERE platform = ? AND confirmed = 0)
            """,
            (
                platform,
                float(amount),
                currency,
                fx_rate_usd,
                account.key if account else None,
                account.key if account else None,
                *(account or (None, None, None)),
                platform,
            ),
        )
        await db.commit()
        return cursor.lastrowid if cursor.rowcount else None
    finally:
        await db.close()


async def withdraw_recovered_payout(
    platform: str,
    regained: float,
    within_hours: int = 24,
    currency: str | None = None,
    *,
    account: PayoutAccount | None = None,
) -> bool:
    """Delete a recent unconfirmed payout guess, and its alert, once the money came back.

    A provider that answers 0 (or a bad number) for one reading and then recovers
    looks exactly like a cashout to ``record_probable_payout``, and the question
    then waits forever for someone to reject it: Honeygain did this on 2026-08-31,
    25.72 -> one low reading -> 25.79 the next day, with no payout in its history.

    ``regained`` is the rise since the previous reading, not the balance itself: a
    partial cashout from 40 to 25 records 15, and a following reading of 25 must
    not count as 15 coming back. A real payout never jumps back by its own amount
    (at least the provider's minimum cashout) in one reading; a bad reading does.
    The question and its alert go in one transaction on a connection of its own.
    On the shared connection another task could commit between the two deletes
    (leaving an alert with no question behind it if the second one failed), and a
    rollback there would also throw away that task's unsaved work.

    With ``currency``, only a question in that currency can be withdrawn: on a
    multi-coin pool a rise of 500 SHIB says nothing about a 0.03 XMR payout.
    With ``account``, only a question from the current account can be withdrawn.
    """
    query = (
        "DELETE FROM payouts WHERE platform = ? AND confirmed = 0 AND amount <= ? AND detected_at >= datetime('now', ?)"
    )
    params: list[Any] = [platform, float(regained), f"-{int(within_hours)} hours"]
    if currency is not None:
        query += " AND UPPER(COALESCE(currency, 'USD')) = UPPER(?)"
        params.append(currency or "USD")
    if account is not None:
        query += """
            AND detected_at > (
                SELECT COALESCE(updated_at, '') FROM config WHERE key = ? AND value = ? AND updated_at IS ?
            )
        """
        params.extend(account)
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(query, params)
            withdrawn = cursor.rowcount > 0
            if withdrawn:
                await db.execute("DELETE FROM alerts WHERE kind = 'payout' AND subject = ?", (platform,))
            await db.commit()
            return withdrawn
        except BaseException:
            await db.rollback()
            raise


async def confirm_payout(payout_id: int, method: str = "") -> bool:
    """Mark a probable payout as real. Only a human should reach this."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "UPDATE payouts SET confirmed = 1, method = ?, confirmed_at = datetime('now') "
            "WHERE id = ? AND confirmed = 0",
            (method, payout_id),
        )
        await db.commit()
        return cursor.rowcount > 0
    finally:
        await db.close()


async def reject_payout(payout_id: int) -> bool:
    """Delete a probable payout the user says was not one.

    Deleted rather than flagged: a rejected guess is not data about earnings,
    and keeping it invites some later query from counting it.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("DELETE FROM payouts WHERE id = ? AND confirmed = 0", (payout_id,))
        await db.commit()
        return cursor.rowcount > 0
    finally:
        await db.close()


class PendingPayoutError(Exception):
    """A detected payout for this platform is still waiting for the user's answer."""

    def __init__(self, payout_id: int) -> None:
        super().__init__(f"payout {payout_id} is pending")
        self.payout_id = payout_id


async def add_manual_payout(
    platform: str,
    amount: float,
    currency: str = "USD",
    fx_rate_usd: float | None = None,
    method: str = "",
    paid_on: str | None = None,
) -> int:
    """Record a cash-out the user tells us about, confirmed from the start.

    Detection only sees a drop between two readings, so it misses cash-outs made
    before CashPilot was installed, ones on services with no documented minimum,
    and ones a user rejected by mistake. Without a way to enter them, lifetime
    earnings stay low forever. ``paid_on`` (YYYY-MM-DD) dates it; default now.

    Raises ``PendingPayoutError`` while a detected payout for the platform waits
    for confirmation: that prompt may be this same cash-out, so it is answered first.
    """
    detected_at = f"{paid_on} 12:00:00" if paid_on else None
    # Own connection and BEGIN IMMEDIATE: the pending check and the insert must
    # be one step, or the collector can file a probable payout between them and
    # the same cash-out gets counted twice once the user confirms the prompt.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT id FROM payouts WHERE platform = ? AND confirmed = 0 LIMIT 1",
                (platform,),
            )
            pending = await cursor.fetchone()
            if pending:
                raise PendingPayoutError(int(pending[0]))
            cursor = await db.execute(
                "INSERT INTO payouts (platform, amount, currency, fx_rate_usd, confirmed, method, detected_at, "
                "confirmed_at) VALUES (?, ?, ?, ?, 1, ?, COALESCE(?, datetime('now')), datetime('now'))",
                (platform, float(amount), currency, fx_rate_usd, method, detected_at),
            )
            await db.commit()
            return int(cursor.lastrowid)
        except BaseException:
            await db.rollback()
            raise


async def delete_confirmed_payout(payout_id: int) -> bool:
    """Remove a confirmed payout entered or confirmed by mistake.

    The way back out of ``confirm_payout`` and ``add_manual_payout``: a wrong
    entry would otherwise inflate lifetime earnings with no means to correct it.
    Unconfirmed guesses keep their own route, ``reject_payout``.
    """
    db = await _get_db()
    try:
        cursor = await db.execute("DELETE FROM payouts WHERE id = ? AND confirmed = 1", (payout_id,))
        await db.commit()
        return cursor.rowcount > 0
    finally:
        await db.close()


async def get_payouts(platform: str | None = None, confirmed_only: bool = False) -> list[dict[str, Any]]:
    """Payout rows, newest first."""
    query = "SELECT * FROM payouts"
    clauses: list[str] = []
    params: list[Any] = []
    if platform:
        clauses.append("platform = ?")
        params.append(platform)
    if confirmed_only:
        clauses.append("confirmed = 1")
    if clauses:
        query += " WHERE " + " AND ".join(clauses)
    query += " ORDER BY detected_at DESC"

    db = await _get_db()
    try:
        cursor = await db.execute(query, params)
        rows = await cursor.fetchall()
        return [dict(r) for r in rows]
    finally:
        await db.close()


async def iter_confirmed_payouts(start: str, end: str) -> AsyncIterator[aiosqlite.Row]:
    """Stream confirmed payouts for the export, oldest first."""
    async with aiosqlite.connect(f"{DB_PATH.resolve().as_uri()}?mode=ro", uri=True) as db:
        db.row_factory = aiosqlite.Row
        async with db.execute(
            "SELECT platform, amount, currency, fx_rate_usd, method, detected_at "
            "FROM payouts WHERE confirmed = 1 AND substr(detected_at, 1, 10) BETWEEN ? AND ? "
            "ORDER BY detected_at, id",
            (start, end),
        ) as cursor:
            async for row in cursor:
                yield row


async def has_income_in_year(year: int) -> bool:
    """Whether the income export has anything for this calendar year (UTC days).

    A reading above zero or a confirmed payout is enough: the export itself
    decides what each one is worth.
    """
    start, stop = f"{year:04d}-01-01", f"{year + 1:04d}-01-01"
    db = await _get_db()
    try:
        for query in (
            "SELECT 1 FROM earnings WHERE balance > 0 AND date >= ? AND date < ? LIMIT 1",
            "SELECT 1 FROM payouts WHERE confirmed = 1 AND detected_at >= ? AND detected_at < ? LIMIT 1",
        ):
            cursor = await db.execute(query, (start, stop))
            if await cursor.fetchone() is not None:
                return True
        return False
    finally:
        await db.close()


async def get_confirmed_payout_totals() -> dict[str, float]:
    """Confirmed payout total per platform, in USD.

    Uses the fx rate recorded when the payout landed, so a token payout keeps
    the value it actually had rather than being restated by today's price.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            # COALESCE(fx_rate_usd, 1.0) would price an unrated token payout at
            # PARITY WITH USD — a 500 MYST payout becomes $500 instead of ~$15.
            # A payout whose rate was never captured is not worth "the same
            # number of dollars"; it is worth an unknown amount, so it is
            # excluded and counted separately rather than silently invented.
            "SELECT platform, "
            "  SUM(CASE WHEN currency = 'USD' THEN amount "
            "           WHEN fx_rate_usd IS NOT NULL THEN amount * fx_rate_usd "
            "           ELSE 0 END) AS total, "
            "  SUM(CASE WHEN currency != 'USD' AND fx_rate_usd IS NULL THEN 1 ELSE 0 END) AS unpriced "
            "FROM payouts WHERE confirmed = 1 GROUP BY platform"
        )
        totals: dict[str, float] = {}
        for row in await cursor.fetchall():
            totals[row["platform"]] = float(row["total"] or 0.0)
            if row["unpriced"]:
                # Say it rather than let the total quietly read low. The
                # alternative — pricing them at parity — reads high by roughly
                # the token's price, which is far worse.
                _logger.warning(
                    "%s: %d confirmed payout(s) have no recorded exchange rate and are "
                    "excluded from the total, which is therefore an UNDERSTATEMENT.",
                    row["platform"],
                    row["unpriced"],
                )
        return totals
    finally:
        await db.close()


async def count_unpriced_confirmed_payouts(exclude: set[str] | None = None) -> int:
    """Confirmed non-USD payouts with no recorded rate, which the USD totals leave out.

    ``exclude`` names platforms whose confirmed payouts the caller does not count.
    """
    db = await _get_db()
    try:
        skip = sorted(exclude or ())
        cursor = await db.execute(
            "SELECT COUNT(*) FROM payouts WHERE confirmed = 1 AND currency != 'USD' AND fx_rate_usd IS NULL"
            + (f" AND platform NOT IN ({', '.join('?' for _ in skip)})" if skip else ""),
            skip,
        )
        row = await cursor.fetchone()
        return int(row[0] or 0)
    finally:
        await db.close()


#: How far back a missing rate can still be filled: CoinGecko's free daily
#: history (exchange_rates.HISTORY_DAYS). A request for 365 days returns the
#: midnight points of the last 365 days counting today, so the oldest day it
#: prices is today minus 364; the window stops there. Older readings are not
#: looked for, so a reading that can never be priced does not cost a request
#: every day.
_BACKFILL_WINDOW = f"-{HISTORY_DAYS - 1} days"


async def currencies_missing_rates(currencies: Collection[str]) -> set[str]:
    """Which of ``currencies`` have a reading or payout in the backfill window with no rate.

    The caller passes the currencies it can price by day (the crypto ids), so
    USD (parity by definition), points (UNPRICED_BY_DESIGN) and fiat never get
    here. A full scan, like the one every dashboard total already does over
    this table, and it decides whether any request goes out at all.
    """
    wanted = sorted({c.upper() for c in currencies})
    if not wanted:
        return set()
    marks = ", ".join("?" for _ in wanted)
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"SELECT UPPER(currency) FROM earnings WHERE fx_rate_usd IS NULL AND UPPER(currency) IN ({marks}) "
            "AND date >= date('now', ?) "
            f"UNION SELECT UPPER(currency) FROM payouts WHERE fx_rate_usd IS NULL AND UPPER(currency) IN ({marks}) "
            "AND substr(detected_at, 1, 10) >= date('now', ?)",
            [*wanted, _BACKFILL_WINDOW, *wanted, _BACKFILL_WINDOW],
        )
        return {row[0] for row in await cursor.fetchall()}
    finally:
        await db.close()


async def fill_missing_rates(currency: str, prices: Mapping[str, float]) -> int:
    """Give each unrated ``currency`` reading and payout the price of its own day.

    ``prices`` maps a UTC date to the USD price of one unit that day. A reading
    is keyed on its ``date``, a payout on the date part of ``detected_at``. A row
    whose day has no price stays NULL: no guess, no nearest day, never today.

    Only rows still NULL are written (the WHERE says so), so a rate a collector
    stored, possibly between the fetch and this write, is never overwritten.
    Returns how many rows got a rate.
    """
    # The rule the totals read rates back with: a zero, negative or NaN price
    # stored here would be believed by nothing, but would stop the row ever
    # being filled again.
    days = [(rate, currency.upper(), day) for day, price in prices.items() if (rate := _usd_rate(currency, price))]
    if not days:
        return 0
    # A connection of its own, like withdraw_probable_payout: on the shared one a
    # rollback after a failed second UPDATE would also throw away a collector's
    # write made between the two awaits, and the collector would then commit
    # and report a reading that was never saved.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        await db.execute("BEGIN IMMEDIATE")
        try:
            earnings = await db.executemany(
                "UPDATE earnings SET fx_rate_usd = ? WHERE fx_rate_usd IS NULL AND UPPER(currency) = ? AND date = ?",
                days,
            )
            payouts = await db.executemany(
                "UPDATE payouts SET fx_rate_usd = ? "
                "WHERE fx_rate_usd IS NULL AND UPPER(currency) = ? AND substr(detected_at, 1, 10) = ?",
                days,
            )
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
        return max(0, earnings.rowcount) + max(0, payouts.rowcount)


async def record_node_figures(platform: str, nodes: Sequence[Mapping[str, Any]], currency: str) -> dict[str, float]:
    """Store what each node said about itself, and return the platform's totals.

    The totals cover EVERY node ever read, not only the ones read this time:
    a node whose worker missed one collection still counts with what it last
    said, so lifetime cannot fall and then jump back by a node's whole history
    (issue #488). A node's lifetime never moves backwards here either.

    Returns ``balance`` (everything waiting to settle), ``lifetime`` (everything
    ever earned) and ``earned`` (earned since CashPilot first read each node,
    the running total the earnings row carries).
    """
    db = await _get_db()
    try:
        for node in nodes:
            # Components of one server account. A worker cannot assert a
            # canonical id or replace the provider's per-node settlement key.
            if node.get("account_id") and node.get("worker_id") is not None:
                await db.execute(
                    "INSERT OR IGNORE INTO node_sources(platform,worker_id,account_id,node) VALUES(?,?,?,?)",
                    (platform, node["worker_id"], node["account_id"], node["node"]),
                )
            await db.execute(
                """
                INSERT INTO node_earnings
                    (platform, node, balance, lifetime, baseline, currency, settled_net, settled_fees)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(platform, node) DO UPDATE SET
                    balance = excluded.balance,
                    lifetime = MAX(node_earnings.lifetime, excluded.lifetime),
                    currency = excluded.currency,
                    -- A history this read could not get keeps the last one.
                    settled_net = COALESCE(excluded.settled_net, node_earnings.settled_net),
                    settled_fees = COALESCE(excluded.settled_fees, node_earnings.settled_fees),
                    updated_at = datetime('now')
                """,
                (
                    platform,
                    str(node["node"]),
                    float(node["balance"]),
                    float(node["lifetime"]),
                    float(node["lifetime"]),
                    currency,
                    _optional_float(node.get("settled_net")),
                    _optional_float(node.get("settled_fees")),
                ),
            )
        await db.commit()
        cursor = await db.execute(
            "SELECT SUM(balance) AS balance, SUM(lifetime) AS lifetime, SUM(lifetime - baseline) AS earned "
            "FROM node_earnings WHERE platform = ? AND currency = ?",
            (platform, currency),
        )
        row = await cursor.fetchone()
        return {k: round(float(row[k] or 0.0), 6) for k in ("balance", "lifetime", "earned")}
    finally:
        await db.close()


async def get_node_ids(platform: str) -> set[str]:
    """Lowercase ids of every node of ``platform`` a worker has ever read."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT node FROM node_earnings WHERE platform = ?", (platform,))
        return {str(row["node"]).lower() for row in await cursor.fetchall()}
    finally:
        await db.close()


def _optional_float(value: Any) -> float | None:
    return None if value is None else float(value)


async def get_node_totals() -> dict[str, dict[str, Any]]:
    """platform -> lifetime, settled amounts and currency, for providers read node by node.

    ``settled_gross`` is what the nodes have already settled on their own:
    lifetime minus what is still waiting. It is a payout, not a drop in
    earnings, but it is gross: the provider keeps a fee on every settlement
    (Mysterium's Hermes fee, about a fifth). ``settled`` is the part that
    reached the wallet, netted with the fee share of the nodes' settlement
    histories, weighted by how much each settled. None when no history was
    ever read: the fee is then unknown, and the gross figure is not wallet money.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT platform, currency, SUM(lifetime) AS lifetime, SUM(lifetime - balance) AS settled, "
            "  SUM(CASE WHEN settled_net IS NOT NULL AND settled_fees IS NOT NULL THEN settled_net END) AS net, "
            "  SUM(CASE WHEN settled_net IS NOT NULL AND settled_fees IS NOT NULL THEN settled_fees END) AS fees "
            "FROM node_earnings GROUP BY platform, currency"
        )
        totals: dict[str, dict[str, Any]] = {}
        for row in await cursor.fetchall():
            gross = max(0.0, float(row["settled"] or 0.0))
            history = float(row["net"] or 0.0) + float(row["fees"] or 0.0)
            fee_share = float(row["fees"] or 0.0) / history if history > 0 else None
            totals[row["platform"]] = {
                "currency": row["currency"],
                "lifetime": round(float(row["lifetime"] or 0.0), 6),
                "settled_gross": round(gross, 6),
                "settled": None if fee_share is None else round(gross * (1.0 - fee_share), 6),
            }
        return totals
    finally:
        await db.close()


async def get_latest_balance(
    platform: str, currency: str | None = None, *, account_key: str | None = None, account_id: str | None = None
) -> float | None:
    """The most recent recorded balance for a platform, or None if never seen.

    None matters: a first-ever reading has nothing to compare against, and
    treating an absent history as zero would make every initial collection look
    like a huge gain — or, for payout detection, make the first reading after a
    fresh install look like a drop.

    With ``currency``, a latest reading in another currency is also None: a
    multi-coin pool whose user switched coins has nothing comparable either.

    With ``account_key``, only server readings from after the account setting
    changed qualify. Older settings without a timestamp retain their baseline.
    """
    db = await _get_db()
    try:
        if account_key is None and account_id is None:
            cursor = await db.execute(
                f"SELECT balance,currency FROM ({_LATEST_BALANCES}) WHERE platform=? ORDER BY date DESC,currency",
                (platform,),
            )
            rows = await cursor.fetchall()
            matches = [r for r in rows if currency is None or r["currency"].upper() == currency.upper()]
            return float(matches[0]["balance"]) if len(matches) == 1 else None
        cursor = await db.execute(
            """
            SELECT balance, currency FROM earnings WHERE platform = ?
            AND source='server' AND (? IS NULL OR account_id=?)
            AND (? IS NULL OR (
                source = 'server' AND created_at > (
                    SELECT COALESCE(updated_at, '') FROM config WHERE key = ? AND value <> ''
                )
            ))
            ORDER BY date DESC, (source = 'server') DESC, id DESC LIMIT 1
            """,
            (platform, account_id, account_id, account_key, account_key),
        )
        row = await cursor.fetchone()
        if row is None:
            return None
        if currency is not None and (row["currency"] or "USD").upper() != (currency or "USD").upper():
            return None
        return float(row["balance"])
    finally:
        await db.close()


async def get_balance_history(platform: str, days: int = 30) -> list[dict[str, Any]]:
    """Oldest-first balance readings for a platform, for rate projection."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            f"""SELECT * FROM ({earning_accounts.readings(balances=True, platform=True)})
                WHERE date >= date('now', :window) ORDER BY date, series""",
            {"platform": platform, "window": f"-{int(days)} days"},
        )
        rows = await cursor.fetchall()
        steps = _EarnedSteps(priced_only=False)
        totals: dict[tuple[str, str], dict[str, Any]] = {}
        for row in rows:
            key = row["date"], row["currency"]
            item = totals.setdefault(
                key,
                dict(
                    date=row["date"],
                    currency=row["currency"],
                    balance=0.0,
                    fx_rate_usd=row["fx_rate_usd"],
                    earned=row["earned"],
                    gain=0.0,
                ),
            )
            if step := steps.feed(row):
                item["gain"] += step.amount
            item["balance"] += row["balance"]
        history = list(totals.values())
        if history:
            # The account total can be above a threshold that none of the
            # individual accounts can reach. Never project a pooled cashout.
            current = await db.execute(
                f"""SELECT MAX(balance) AS largest, COUNT(*) AS accounts
                    FROM ({earning_accounts.readings(balances=True, current=True, platform=True)})""",
                {"platform": platform},
            )
            snapshot = await current.fetchone()
            if snapshot["accounts"] > 1:
                history[-1]["largest_balance"] = snapshot["largest"]
        return history
    finally:
        await db.close()


async def get_server_daily_lows(platform: str, days: int = 90) -> list[dict[str, Any]]:
    """Oldest-first days this server read ``platform``: each day's low, last
    balance, unit and the payout address it was read for (None unknown, '' more
    than one).

    Every day, bound or not, so a caller can see that a newer day breaks a run
    (CashPilot-ftrt). A client's pushed history is not this server's reading.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            """SELECT date, daily_low, balance, currency, payout_address FROM earnings e
               JOIN source_accounts a USING(platform,source,account_id)
               WHERE platform=? AND source='server' AND a.retired=0 AND date>=date('now',?)
               ORDER BY date ASC""",
            (platform, f"-{int(days)} days"),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_state_backups() -> dict[tuple[str, int], dict[str, Any]]:
    """(slug, worker_id) -> the confirmed backup of that service on that box."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT slug, worker_id, state_id, method, confirmed_at FROM state_backups")
        return {(r["slug"], int(r["worker_id"])): dict(r) for r in await cursor.fetchall()}
    finally:
        await db.close()


async def confirm_state_backup(slug: str, worker_id: int, state_id: str | None, method: str) -> None:
    """Record that ``slug``'s state on ``worker_id`` is backed up, as of now."""
    db = await _get_db()
    try:
        await db.execute(
            "INSERT INTO state_backups (slug, worker_id, state_id, method, confirmed_at) "
            "VALUES (?, ?, ?, ?, datetime('now')) "
            "ON CONFLICT (slug, worker_id) DO UPDATE SET state_id = excluded.state_id, "
            "method = excluded.method, confirmed_at = excluded.confirmed_at",
            (slug, int(worker_id), state_id, method),
        )
        await db.commit()
    finally:
        await db.close()


async def clear_state_backup(slug: str, worker_id: int) -> None:
    """Withdraw a confirmation, so the service shows as not backed up again."""
    db = await _get_db()
    try:
        await db.execute("DELETE FROM state_backups WHERE slug = ? AND worker_id = ?", (slug, int(worker_id)))
        await db.commit()
    finally:
        await db.close()


#: Longest text an audit row keeps in one field; a row is a note, not a log.
_AUDIT_FIELD_MAX = 300


async def add_audit_event(
    action: str,
    target: str,
    outcome: str,
    *,
    actor: dict[str, Any] | None = None,
    worker_id: int | None = None,
    detail: str = "",
) -> None:
    """Append one row to the owner-action audit table (see ``audit_events`` above).

    ``actor`` is the user dict the auth guards return. Never pass a secret in
    ``target`` or ``detail``: the owner reads them back through /api/audit.
    """
    uid = actor.get("uid") if isinstance(actor, dict) else None
    name = actor.get("u") if isinstance(actor, dict) else None
    db = await _get_db()
    try:
        await db.execute(
            "INSERT INTO audit_events (action, target, outcome, actor, actor_uid, worker_id, detail) "
            "VALUES (?, ?, ?, ?, ?, ?, ?)",
            (
                str(action)[:_AUDIT_FIELD_MAX],
                str(target or "")[:_AUDIT_FIELD_MAX],
                str(outcome)[:_AUDIT_FIELD_MAX],
                str(name)[:_AUDIT_FIELD_MAX] if name is not None else None,
                uid if isinstance(uid, int) else None,
                int(worker_id) if worker_id is not None else None,
                str(detail or "")[:_AUDIT_FIELD_MAX],
            ),
        )
        await db.commit()
    finally:
        await db.close()


async def get_audit_events(limit: int = 100) -> list[dict[str, Any]]:
    """The newest audit rows first, at most ``limit`` (1 to 1000)."""
    limit = max(1, min(int(limit), 1000))
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, created_at, action, target, outcome, actor, actor_uid, worker_id, detail "
            "FROM audit_events ORDER BY id DESC LIMIT ?",
            (limit,),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


# --- Money waiting (app/obligations.py; table obligation_state above) ---


async def get_obligation_state() -> dict[tuple[str, str], dict[str, Any]]:
    """Every obligation_state row, keyed by (slug, rule)."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM obligation_state")
        return {(r["slug"], r["rule"]): dict(r) for r in await cursor.fetchall()}
    finally:
        await db.close()


async def set_obligation_anchors(anchors: list[tuple[str, str, str | None, bool]]) -> None:
    """Store (or clear, with None) the clock start of each (slug, rule).

    Only the anchor columns change: a Done, Snooze or mute on the same row stays.
    """
    if not anchors:
        return
    db = await _get_db()
    try:
        for slug, rule, anchor_at, censored in anchors:
            await db.execute(
                "INSERT INTO obligation_state (slug, rule, anchor_at, anchor_censored) VALUES (?, ?, ?, ?) "
                "ON CONFLICT (slug, rule) DO UPDATE SET anchor_at = excluded.anchor_at, "
                "anchor_censored = excluded.anchor_censored, updated_at = datetime('now')",
                (slug, rule, anchor_at, 1 if censored else 0),
            )
        await db.commit()
    finally:
        await db.close()


async def set_obligation_action(
    slug: str,
    rule: str,
    *,
    updated_by: int | None,
    done_for: str | None = None,
    done_at: str | None = None,
    snoozed_until: str | None = None,
    muted: bool | None = None,
) -> None:
    """Record what a user did with one reminder. Unnamed columns keep their value."""
    sets = ["updated_by = ?", "updated_at = datetime('now')"]
    params: list[Any] = [updated_by]
    if done_for is not None:
        sets += ["done_for = ?", "done_at = ?"]
        params += [done_for, done_at]
    if snoozed_until is not None:
        sets.append("snoozed_until = ?")
        params.append(snoozed_until)
    if muted is not None:
        sets.append("muted = ?")
        params.append(1 if muted else 0)
    db = await _get_db()
    try:
        await db.execute(
            "INSERT INTO obligation_state (slug, rule) VALUES (?, ?) ON CONFLICT (slug, rule) DO NOTHING",
            (slug, rule),
        )
        await db.execute(
            f"UPDATE obligation_state SET {', '.join(sets)} WHERE slug = ? AND rule = ?",  # noqa: S608 - fixed column names
            (*params, slug, rule),
        )
        await db.commit()
    finally:
        await db.close()


# --- Daily rewards (app/claims.py; tables claim_state and claim_log above) ---

_CLAIM_STATE_COLUMNS = frozenset(
    {
        "auto_enabled",
        "enabled_by",
        "enabled_at",
        "paused",
        "failures",
        "posts",
        "posts_window",
        "next_attempt_at",
        "status_due",
        "status_amount",
        "status_currency",
        "status_at",
        "hold_until",
        "notify_pending",
        "login_fp",
        "status_fp",
    }
)


async def get_claim_state() -> dict[str, dict[str, Any]]:
    """Every claim_state row, keyed by slug."""
    db = await _get_db()
    try:
        cursor = await db.execute("SELECT * FROM claim_state")
        return {r["slug"]: dict(r) for r in await cursor.fetchall()}
    finally:
        await db.close()


async def set_claim_state(slug: str, **values: Any) -> None:
    """Set some columns of one service's claim_state row. Unnamed columns keep their value."""
    unknown = set(values) - _CLAIM_STATE_COLUMNS
    if unknown:
        raise ValueError(f"claim_state has no column {', '.join(sorted(unknown))}")
    db = await _get_db()
    try:
        await db.execute("INSERT INTO claim_state (slug) VALUES (?) ON CONFLICT (slug) DO NOTHING", (slug,))
        if values:
            sets = ", ".join(f"{column} = ?" for column in values)
            await db.execute(
                f"UPDATE claim_state SET {sets}, updated_at = datetime('now') WHERE slug = ?",  # noqa: S608 - names checked above
                (*values.values(), slug),
            )
        await db.commit()
    finally:
        await db.close()


async def turn_off_claim_auto(slug: str, enabled_at: str | None) -> bool:
    """Switch off the auto-claim consent given at ``enabled_at``. True only for the call that switched it.

    One conditional UPDATE, so two readers that find the same stale switch at
    once write one audit row between them, not two. ``enabled_at`` is the
    consent the caller found stale: a newer yes given meanwhile (another
    ``enabled_at``) is not the one it checked, and stays on.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "UPDATE claim_state SET auto_enabled = 0, next_attempt_at = NULL, updated_at = datetime('now') "
            "WHERE slug = ? AND auto_enabled = 1 AND enabled_at IS ?",
            (slug, enabled_at),
        )
        await db.commit()
        return cursor.rowcount > 0
    finally:
        await db.close()


async def add_claim_log(
    slug: str,
    *,
    at: str,
    trigger: str,
    result: str,
    amount: float | None = None,
    currency: str | None = None,
    detail: str = "",
    actor: int | None = None,
    login_fp: str | None = None,
) -> None:
    db = await _get_db()
    try:
        await db.execute(
            "INSERT INTO claim_log (slug, at, trigger, result, amount, currency, detail, actor, login_fp) "
            "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            (slug, at, trigger, result, amount, currency, detail, actor, login_fp),
        )
        await db.commit()
    finally:
        await db.close()


async def get_claim_log(slug: str, limit: int = 50) -> list[dict[str, Any]]:
    """The newest claim_log rows of one service, newest first."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT at, trigger, result, amount, currency, detail FROM claim_log WHERE slug = ? "
            "ORDER BY at DESC, id DESC LIMIT ?",
            (slug, max(1, min(int(limit), 500))),
        )
        return [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()


async def get_claim_marks(before: str | None = None, logins: dict[str, str] | None = None) -> dict[str, dict[str, Any]]:
    """Per slug: the newest row, the newest claimed/skipped time and the newest opened time.

    ``before`` (an ISO time) leaves out rows written later: a row from a clock
    that ran ahead must not hide the real claims before it. ``logins`` maps a
    slug to the saved login's fingerprint: a claim or skip written for another
    account does not close this one's window. A row with no fingerprint (no
    login then, or written before they were kept) counts for any account.

    One statement, so the newest row and the marks come from one snapshot: a
    claim written between two reads cannot show as the newest row while the
    window still reads open.
    """
    cutoff = before or "9999"
    db = await _get_db()
    try:
        cursor = await db.execute(
            """
            WITH ranked AS (
                SELECT l.*, ROW_NUMBER() OVER (PARTITION BY l.slug ORDER BY l.at DESC, l.id DESC) AS newest
                FROM claim_log l WHERE l.at <= ?
            )
            SELECT r.slug,
                   MAX(CASE WHEN r.result IN ('claimed', 'skipped')
                             AND (r.login_fp IS NULL OR c.value IS NULL OR r.login_fp = c.value)
                            THEN r.at END) AS last_satisfied,
                   MAX(CASE WHEN r.result = 'opened' THEN r.at END) AS last_opened,
                   MAX(CASE WHEN r.newest = 1 THEN r.at END) AS last_at,
                   MAX(CASE WHEN r.newest = 1 THEN r.trigger END) AS last_trigger,
                   MAX(CASE WHEN r.newest = 1 THEN r.result END) AS last_result,
                   MAX(CASE WHEN r.newest = 1 THEN r.amount END) AS last_amount,
                   MAX(CASE WHEN r.newest = 1 THEN r.currency END) AS last_currency,
                   MAX(CASE WHEN r.newest = 1 THEN r.detail END) AS last_detail
            FROM ranked r LEFT JOIN json_each(?) c ON c.key = r.slug
            GROUP BY r.slug
            """,
            (cutoff, json.dumps(logins or {})),
        )
        marks = {}
        for r in await cursor.fetchall():
            row = dict(r)
            marks[row["slug"]] = {
                "last_satisfied": row["last_satisfied"],
                "last_opened": row["last_opened"],
                "last": {
                    key: row[f"last_{key}"] for key in ("at", "trigger", "result", "amount", "currency", "detail")
                },
            }
        return marks
    finally:
        await db.close()


async def get_owner_timezone() -> str | None:
    """The first owner's saved timezone, or None when they never chose one."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT p.timezone FROM users u JOIN user_preferences p ON p.user_id = u.id "
            "WHERE u.role = 'owner' ORDER BY u.id LIMIT 1"
        )
        row = await cursor.fetchone()
        return str(row["timezone"]) if row and row["timezone"] else None
    finally:
        await db.close()


# --- Identity ledger (issue #740; table device_identities above) ---

#: Longest identifier the ledger keeps. Device names and ids are short; a longer
#: value is not one, and is left out rather than cut.
IDENTITY_VALUE_MAX = 256


def _identity_keys(slug: str) -> dict[str, str]:
    """The env keys of ``slug`` the catalog marks as identifiers (``catalog.identity_keys``)."""
    try:
        return catalog.identity_keys(catalog.get_service(slug))
    except Exception:  # noqa: BLE001 - a catalog problem must not break a removal
        _logger.warning("Could not read the identifier keys of %s", slug, exc_info=True)
        return {}


def _identity_value(value: Any) -> str:
    text = str(value if value is not None else "").strip()
    return text if 0 < len(text) <= IDENTITY_VALUE_MAX else ""


async def _active_identity_rows(db: Any, slug: str, worker_id: int) -> list[dict[str, Any]]:
    cursor = await db.execute(
        "SELECT id, instance, name, value_encrypted, holders FROM device_identities "
        "WHERE slug = ? AND worker_id = ? AND kind = 'env' AND status = 'active'",
        (slug, worker_id),
    )
    return [dict(r) for r in await cursor.fetchall()]


async def prior_deployment_spec(slug: str, worker_id: int, *, clear: bool = False) -> dict[str, Any] | None:
    """The spec a worker's current one replaced (see deployment_specs); ``clear`` forgets it."""
    db = await _get_db()
    try:
        if clear:
            await db.execute(
                "UPDATE deployment_specs SET prior_spec_encrypted = NULL WHERE slug = ? AND worker_id = ?",
                (slug, worker_id),
            )
            await db.commit()
            return None
        cursor = await db.execute(
            "SELECT prior_spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?", (slug, worker_id)
        )
        row = await cursor.fetchone()
        return _decode_spec(row["prior_spec_encrypted"] or "", slug) if row else None
    finally:
        await db.close()


async def forget_env_value(
    slug: str, worker_id: int, key: str, *, confirmed_wallet_seed: str | None = None
) -> tuple[bool, bool]:
    """Drop env var ``key`` from every record of ``slug`` on ``worker_id``: its spec, the one it replaced, and the fleet row.

    After a Docker deploy the node holds the seed in its file and save_deployment
    just wrote this worker's fleet row. For a refused Desktop deploy, verify
    fleet row ownership and that each seed matches the owner's supplied copy.
    An empty confirmation keeps every nonempty seed. Returns (removed, retained).

    Encrypted with the key that sits next to the database, an old copy is as
    good as the value. So its own connection zeroes what the update replaces
    (secure_delete, as _activity_connect does), and the WAL, which still holds
    the frames that wrote it, is emptied after.
    """
    db = await _activity_connect()
    try:
        if confirmed_wallet_seed is not None:
            # Keep the ownership check and the rewrites in one SQLite snapshot.
            await db.execute("BEGIN IMMEDIATE")
        cursor = await db.execute(
            "SELECT spec_encrypted, prior_spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id = ?",
            (slug, worker_id),
        )
        row = await cursor.fetchone()
        removed = retained = False
        if row:
            current, kept_current = _without_env(row["spec_encrypted"], slug, key, confirmed_wallet_seed)
            prior, kept_prior = _without_env(row["prior_spec_encrypted"], slug, key, confirmed_wallet_seed)
            retained = kept_current or kept_prior
            if current is not None or prior is not None:
                await db.execute(
                    "UPDATE deployment_specs SET spec_encrypted = COALESCE(?, spec_encrypted), "
                    "prior_spec_encrypted = COALESCE(?, prior_spec_encrypted) WHERE slug = ? AND worker_id = ?",
                    (current, prior, slug, worker_id),
                )
                removed = True
        cursor = await db.execute("SELECT container_id, spec_encrypted FROM deployments WHERE slug = ?", (slug,))
        fleet = await cursor.fetchone()
        if fleet and (
            confirmed_wallet_seed is None or await _fleet_spec_belongs_to_worker(db, slug, worker_id, fleet, row)
        ):
            blob, kept_fleet = _without_env(fleet["spec_encrypted"], slug, key, confirmed_wallet_seed)
            retained |= kept_fleet
            if blob is not None:
                await db.execute("UPDATE deployments SET spec_encrypted = ? WHERE slug = ?", (blob, slug))
                removed = True
        if confirmed_wallet_seed is not None:
            # The owner typed this phrase, so it goes from the unknown-owner record too.
            for holder in (worker_id, _UNKNOWN_WALLET_WORKER):
                phrases = await _read_retained_phrases(db, slug, holder)
                if confirmed_wallet_seed in phrases:
                    phrases.remove(confirmed_wallet_seed)
                    await _write_retained_phrases(db, slug, holder, phrases)
                    removed = True
                if holder == worker_id:
                    retained |= bool(phrases)
        await db.commit()
        if removed or confirmed_wallet_seed is None:
            cursor = await db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
            if (busy := await cursor.fetchone()) and busy[0]:
                # A reader kept it: the next checkpoint folds and drops those frames.
                _logger.warning("WAL checkpoint after forgetting %s of %s was busy", key, slug)
        return removed, retained
    finally:
        await db.close()


async def _fleet_spec_belongs_to_worker(
    db: Any, slug: str, worker_id: int, fleet: aiosqlite.Row, spec: aiosqlite.Row | None
) -> bool:
    """Match the fleet container to a heartbeat, or its encrypted spec to the same save."""
    owners = await _fleet_container_owners(db, slug, fleet["container_id"])
    return owners == {worker_id} if owners else _fleet_spec_matches(spec, fleet)


async def _fleet_container_owners(db: Any, slug: str, recorded_id: str) -> set[int]:
    if not recorded_id:
        return set()
    cursor = await db.execute("SELECT id, containers FROM workers")
    return {row["id"] for row in await cursor.fetchall() if _runs_container(row["containers"], slug, recorded_id)}


def _fleet_spec_matches(spec: aiosqlite.Row | None, fleet: aiosqlite.Row) -> bool:
    # save_deployment writes the same Fernet token to both rows. Two saves of
    # the same settings still have different tokens.
    blob = fleet["spec_encrypted"] or ""
    return spec is not None and blob.startswith(_ENC_PREFIX) and blob == spec["spec_encrypted"]


def _without_env(blob: str | None, slug: str, key: str, confirmed_wallet_seed: str | None) -> tuple[str | None, bool]:
    """Return an updated encrypted spec, and whether an unconfirmed seed was kept."""
    spec = _decode_spec(blob or "", slug)
    env = (spec or {}).get("env")
    if not isinstance(env, dict) or key not in env:
        return None, False
    if confirmed_wallet_seed is not None:
        saved = wallet_seed.normalize(env[key])
        if saved and saved != confirmed_wallet_seed:
            return None, True
    return encrypt_value(json.dumps({**spec, "env": {k: v for k, v in env.items() if k != key}}, sort_keys=True)), False


async def active_identity_values(slug: str, worker_id: int) -> dict[str, dict[str, str]]:
    """Each copy of ``slug`` on a worker with an active row: its active values, by key name."""
    db = await _get_db()
    try:
        out: dict[str, dict[str, str]] = {}
        for row in await _active_identity_rows(db, slug, worker_id):
            out.setdefault(str(row["instance"]), {})[row["name"]] = decrypt_value(row["value_encrypted"])
        return out
    finally:
        await db.close()


async def active_identity_copies(slug: str, worker_id: int) -> set[str]:
    """The copies of ``slug`` on a worker that have an active ledger row: '1', '2', 'p7'."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT DISTINCT instance FROM device_identities "
            "WHERE slug = ? AND worker_id = ? AND kind = 'env' AND status = 'active'",
            (slug, worker_id),
        )
        return {str(row["instance"]) for row in await cursor.fetchall()}
    finally:
        await db.close()


async def active_extra_copies(worker_id: int) -> set[tuple[str, int]]:
    """Each (slug, copy above the first) with an active ledger row on a worker."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT DISTINCT slug, instance FROM device_identities WHERE worker_id = ? AND kind = 'env' AND status = 'active'",
            (worker_id,),
        )
        rows = await cursor.fetchall()
    finally:
        await db.close()
    return {
        (row["slug"], int(row["instance"]))
        for row in rows
        if str(row["instance"]).isdigit() and int(row["instance"]) > 1
    }


async def record_identities(
    slug: str,
    worker_id: int,
    values: Mapping[str, Mapping[str, Any]],
    *,
    scope: str = "copies",
    if_record: Mapping[str, Any] | None = None,
) -> bool:
    """Record the identifier values one worker now runs ``slug`` with.

    ``values`` maps a copy (``instance``: "1", "2", .., "p<proxy id>", or "u<n>"
    for copy n's unconfirmed ids, PENDING_COPY_PREFIX) to its env;
    only the keys the catalog marks as identifiers are kept. A copy whose value
    changed gets a new active row and its old value is retired, not lost. With
    ``scope="copies"`` (a deploy, which decides every on-box copy) an on-box copy
    absent from ``values`` is retired too; ``scope="given"`` touches only the
    copies named (a proxied copy). ``if_record``: write only while that spec is
    still the worker's deploy record of ``slug``, so a proof read before a
    removal cannot bring the removed copy's ids back after it. False: that spec
    was no longer the record, so nothing was written and the caller may retry.
    """
    keys = _identity_keys(slug)
    if not keys:
        return True
    wanted = _wanted_identities(keys, values)
    # Own connection and BEGIN IMMEDIATE: the read and the writes below are one
    # step. On the shared connection two deploys at once (two proxied copies
    # added together) both read "no row" and both inserted an active one.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            applied = if_record is None or await _deploy_records(db, slug, worker_id) == [(worker_id, dict(if_record))]
            if applied:
                await _record_identities_locked(db, slug, worker_id, keys, values, wanted, scope)
                await _retire_if_worker_gone(db, slug, worker_id)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
    return applied


async def _retire_if_worker_gone(db: Any, slug: str, worker_id: int) -> None:
    """A write that finished after its box was deleted: its ids are retired as
    delete_worker retires them, so the replacement box is offered them and the
    owner may forget them (issue #740)."""
    cursor = await db.execute("SELECT 1 FROM workers WHERE id = ?", (worker_id,))
    if await cursor.fetchone() is None:
        await db.execute(
            "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') "
            "WHERE slug = ? AND worker_id = ? AND status = 'active'",
            (slug, worker_id),
        )


def _wanted_identities(keys: Mapping[str, str], values: Mapping[str, Mapping[str, Any]]) -> dict[tuple[str, str], str]:
    """(copy, key) -> value for each identifier ``values`` sets."""
    wanted: dict[tuple[str, str], str] = {}
    for instance, env in values.items():
        for key in keys:
            value = _identity_value((env or {}).get(key))
            if value:
                wanted[(str(instance), key)] = value
    return wanted


#: The ledger copy that holds the ids a deploy of copy ``n`` sent and the
#: worker never answered: ``u<n>``, and ``u<n>.<k>`` for a second attempt with
#: other ids while the first is unconfirmed. Beside the copy's own row, not in it.
PENDING_COPY_PREFIX = "u"

#: How long the ids of a deploy the worker never answered stay claimed while no
#: heartbeat shows them running. The worker pulls the image before it touches
#: the running container, so a heartbeat during the pull still shows the old
#: ids. A worker creates nothing past constants.DEPLOY_DEADLINE_SECONDS (1 h)
#: from the request, and Docker's timeouts end what follows within minutes, so
#: by the time this runs out the deploy is over: what a heartbeat shows then is
#: what runs. A worker from before that deadline has none, and says so by not
#: listing the ``deploy_deadline`` feature: its holds never run out this way.
#: Until this runs out the owner cannot forget a hold either (delete_identity).
PENDING_IDENTITY_SECONDS = 6 * 3600


def pending_copy_number(instance: str) -> int | None:
    """The copy an unconfirmed-ids ledger copy (``u<n>`` or ``u<n>.<k>``) is for; None for any other."""
    if not instance.startswith(PENDING_COPY_PREFIX):
        return None
    n = instance[len(PENDING_COPY_PREFIX) :].split(".", 1)[0]
    return int(n) if n.isdigit() else None


async def hold_pending_identities(slug: str, worker_id: int, copy: int, env: Mapping[str, Any]) -> str | None:
    """Hold the ids a deploy of copy ``copy`` is about to send, unconfirmed, until the worker answers.

    Each attempt with other ids gets its own ledger copy, so a second
    unanswered deploy never drops the first one's ids: the worker may still
    land either. The same ids again refresh their row and count one more
    deploy on it (``holders``), in the same step: an earlier deploy of them may
    still be in flight or unanswered, so the hold must outlast this deploy's
    answer too (issue #759). Returns the ledger copy, which
    release_pending_identities lets go of once the worker answered; None when
    there are no ids.
    """
    keys = _identity_keys(slug)
    ids = {key: value for (_, key), value in _wanted_identities(keys, {"": env}).items()}
    if not ids:
        return None
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            held: dict[str, dict[str, str]] = {}
            for row in await _active_identity_rows(db, slug, worker_id):
                if pending_copy_number(str(row["instance"])) == int(copy):
                    held.setdefault(str(row["instance"]), {})[row["name"]] = decrypt_value(row["value_encrypted"])
            instance = next((i for i, have in held.items() if have == ids), None)
            created = instance is None
            if instance is None:
                instance, attempt = f"{PENDING_COPY_PREFIX}{int(copy)}", 1
                while instance in held:
                    attempt += 1
                    instance = f"{PENDING_COPY_PREFIX}{int(copy)}.{attempt}"
            values = {instance: env}
            await _record_identities_locked(
                db, slug, worker_id, keys, values, _wanted_identities(keys, values), "given"
            )
            # A new hold (or a revived one, whose old count belongs to a deploy
            # that is over) starts at one deploy; a shared one counts this one too.
            await db.execute(
                f"UPDATE device_identities SET holders = {'1' if created else 'holders + 1'} "
                "WHERE slug = ? AND worker_id = ? AND instance = ? AND kind = 'env' AND status = 'active'",
                (slug, worker_id, instance),
            )
            await _retire_if_worker_gone(db, slug, worker_id)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
    return instance


async def release_pending_identities(slug: str, worker_id: int, instance: str, env: Mapping[str, Any]) -> None:
    """End the hold ``instance`` that hold_pending_identities created for ``env``, once the worker answered its deploy.

    Its rows are deleted, not retired: an answered deploy leaves no unconfirmed
    row behind, so a refused id is not listed or offered for reuse as if it ran,
    and one a heartbeat already made the copy's row leaves only that row. Only
    while ``instance`` still holds exactly those ids, read and deleted in one
    step: once the hold has ended another way, a second deploy to the same copy
    may reuse the name for its own ids, which this answer must not end. While
    another deploy of the same ids is still in flight (``holders`` above one)
    the rows stay and count one deploy fewer, in that same step (issue #759).
    """
    keys = _identity_keys(slug)
    ids = {key: value for (_, key), value in _wanted_identities(keys, {"": env}).items()}
    if not ids:
        return
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            rows = [r for r in await _active_identity_rows(db, slug, worker_id) if r["instance"] == instance]
            if {r["name"]: decrypt_value(r["value_encrypted"]) for r in rows} == ids:
                if max(int(r["holders"]) for r in rows) > 1:
                    await db.executemany(
                        "UPDATE device_identities SET holders = holders - 1 WHERE id = ?", [(r["id"],) for r in rows]
                    )
                else:
                    await db.executemany("DELETE FROM device_identities WHERE id = ?", [(r["id"],) for r in rows])
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def pending_identities(worker_id: int) -> list[dict[str, Any]]:
    """Each attempt on a worker with unconfirmed ids: its slug, ledger copy, copy number, ids and age in seconds."""
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT slug, instance, name, value_encrypted, "
            "(julianday('now') - julianday(last_seen)) * 86400 AS age FROM device_identities "
            "WHERE worker_id = ? AND kind = 'env' AND status = 'active' AND instance LIKE ?",
            (worker_id, f"{PENDING_COPY_PREFIX}%"),
        )
        found: dict[tuple[str, str], dict[str, Any]] = {}
        for row in await cursor.fetchall():
            instance = str(row["instance"])
            copy = pending_copy_number(instance)
            if copy is None:
                continue
            entry = found.setdefault(
                (row["slug"], instance),
                {"slug": row["slug"], "instance": instance, "copy": copy, "env": {}, "age": 0.0},
            )
            entry["env"][row["name"]] = decrypt_value(row["value_encrypted"])
            entry["age"] = max(entry["age"], float(row["age"] or 0))
        return list(found.values())
    finally:
        await db.close()


async def settle_pending_identities(
    slug: str, worker_id: int, instance: str, env: Mapping[str, str], *, runs: bool, over: bool = False
) -> None:
    """Settle one attempt's unconfirmed ids (ledger copy ``instance``), while they are still ``env``.

    ``runs`` (a heartbeat proved the copy runs them): they become the copy's own
    row, which retires what it ran before, while the worker still has a deploy
    record of ``slug``. The hold stays beside that row: a removal keeps holds
    and retires the row, and the unanswered deploy may still land after it, so
    only the worker's answer (release_pending_identities) ends the hold, or
    ``over`` (the worker's deploy deadline passed since the hold was last
    written, so the deploy is over and the row alone says what runs). With
    none (a removal, or a first deploy that never got one) the hold stays and
    is refreshed instead: a heartbeat built before a removal proves a container
    the removal stopped, and a copy row with no record is one nothing retires.
    The same when the record was saved after the hold was first written: a
    deploy confirmed since then replaced the copy, and a heartbeat built before
    it must not put the replaced ids back over the newer row. No refresh moves
    that time, so the hold stays held while heartbeats prove it and runs out
    once they stop: both ids stay reserved meanwhile. A hold whose ids the
    copy's own row already holds (a retry of the same ids the worker then
    confirmed) settles as proven, since nothing it replaces is newer: it is
    not refreshed, so ``over`` ends it.
    The hold ends once its time is up with no heartbeat proving it. Otherwise
    they are retired and the copy's row stays as it is. Another attempt on the
    same copy stays held: the worker may still land it. A deploy or a removal
    that settled them first leaves nothing to do.
    """
    keys = _identity_keys(slug)
    copy = pending_copy_number(instance)
    if copy is None:
        return
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            active = await _active_identity_rows(db, slug, worker_id)
            rows = [r for r in active if r["instance"] == instance]
            held = {row["name"]: decrypt_value(row["value_encrypted"]) for row in rows}
            copy_row = {r["name"]: decrypt_value(r["value_encrypted"]) for r in active if r["instance"] == str(copy)}
            promote = (
                runs
                and bool(await _deploy_records(db, slug, worker_id))
                and (copy_row == held or not await _record_after_hold(db, slug, worker_id, instance))
            )
            values: dict[str, Mapping[str, Any]] = {instance: {}}
            if promote:
                values = {str(copy): env}
            elif runs:
                values[instance] = env
            # Retiring one whose time is up: a retry of the same ids that timed
            # out since the caller read its age refreshed it, and holds it again.
            if keys and held and held == dict(env) and (runs or await _pending_aged(db, slug, worker_id, instance)):
                await _record_identities_locked(
                    db, slug, worker_id, keys, values, _wanted_identities(keys, values), "given"
                )
                if promote and over and await _pending_aged(db, slug, worker_id, instance):
                    await db.executemany("DELETE FROM device_identities WHERE id = ?", [(r["id"],) for r in rows])
            await db.commit()
        except BaseException:
            await db.rollback()
            raise


async def _record_after_hold(db: Any, slug: str, worker_id: int, instance: str) -> bool:
    """Whether the worker's deploy record of ``slug`` was saved after unconfirmed ledger copy ``instance`` was first written.

    The record is saved once a deploy's first copy is confirmed, and an
    unanswered copy 1 never saves one, so a record newer than the hold is a
    later deploy the worker confirmed. first_seen, never last_seen: every
    heartbeat and every retry of the same ids refreshes last_seen, which would
    make a replaced hold look newer than the deploy that replaced it. Both
    times are datetime('now'), whole seconds: a hold the worker never answered
    was written before a wait that ran out, so a record saved after it lands
    seconds later, not in the same second.
    """
    cursor = await db.execute(
        "SELECT 1 FROM deployment_specs WHERE slug = ? AND worker_id = ? AND deployed_at > "
        "(SELECT MIN(first_seen) FROM device_identities WHERE slug = ? AND worker_id = ? AND instance = ? "
        "AND kind = 'env' AND status = 'active')",
        (slug, worker_id, slug, worker_id, instance),
    )
    return await cursor.fetchone() is not None


async def _pending_aged(db: Any, slug: str, worker_id: int, instance: str) -> bool:
    """Whether every active row of unconfirmed ledger copy ``instance`` is older than PENDING_IDENTITY_SECONDS."""
    cursor = await db.execute(
        "SELECT COUNT(*) FROM device_identities WHERE slug = ? AND worker_id = ? AND instance = ? "
        "AND kind = 'env' AND status = 'active' AND last_seen > datetime('now', ?)",
        (slug, worker_id, instance, f"-{PENDING_IDENTITY_SECONDS} seconds"),
    )
    row = await cursor.fetchone()
    return not (row and row[0])


async def _record_identities_locked(
    db: Any,
    slug: str,
    worker_id: int,
    keys: Mapping[str, str],
    values: Mapping[str, Mapping[str, Any]],
    wanted: Mapping[tuple[str, str], str],
    scope: str,
) -> None:
    """record_identities inside its write lock."""
    active = await _active_identity_rows(db, slug, worker_id)
    current: dict[tuple[str, str], tuple[int, str]] = {}
    for row in active:
        current[(row["instance"], row["name"])] = (row["id"], decrypt_value(row["value_encrypted"]))
    retire: list[int] = []
    for (instance, key), (row_id, value) in current.items():
        if key not in keys:
            continue
        in_scope = (instance in values) or (scope == "copies" and not instance.startswith("p"))
        if in_scope and wanted.get((instance, key)) != value:
            retire.append(row_id)
    for row_id in retire:
        await db.execute(
            "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') WHERE id = ?",
            (row_id,),
        )
    for (instance, key), value in wanted.items():
        kept = current.get((instance, key))
        if kept and kept[1] == value:
            await db.execute("UPDATE device_identities SET last_seen = datetime('now') WHERE id = ?", (kept[0],))
            continue
        # The same value on the same copy before (a reuse): bring that row
        # back instead of keeping two, so its first_seen stays the real one.
        # Except a hold's: a hold that ended is a deploy that is over, and a
        # new one starts its own time, which _record_after_hold compares with.
        revived = await _find_identity_row(db, slug, worker_id, instance, key, value, status="retired")
        if revived is not None:
            restart = ", first_seen = datetime('now')" if instance.startswith(PENDING_COPY_PREFIX) else ""
            await db.execute(
                "UPDATE device_identities SET status = 'active', retired_at = NULL, last_seen = datetime('now')"
                f"{restart} WHERE id = ?",
                (revived,),
            )
            continue
        await db.execute(
            "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source) "
            "VALUES (?, ?, ?, 'env', ?, ?, 'deploy')",
            (slug, worker_id, instance, key, encrypt_value(value)),
        )


async def _find_identity_row(
    db: Any, slug: str, worker_id: int, instance: str, name: str, value: str, *, status: str
) -> int | None:
    cursor = await db.execute(
        "SELECT id, value_encrypted FROM device_identities "
        "WHERE slug = ? AND worker_id = ? AND instance = ? AND kind = 'env' AND name = ? AND status = ? "
        "ORDER BY id DESC",
        (slug, worker_id, instance, name, status),
    )
    for row in await cursor.fetchall():
        if decrypt_value(row["value_encrypted"]) == value:
            return int(row["id"])
    return None


async def _retire_identity_rows(
    db: Any,
    slug: str,
    worker_id: int | None,
    *,
    proxied: bool = False,
    instances: Collection[str] | None = None,
) -> None:
    """Retire the active rows of ``slug`` (on ``worker_id``, or everywhere when None).

    The on-box copies by default, the proxied copies with ``proxied``, or just
    the copies named in ``instances``. The default leaves the unconfirmed ids
    of a deploy the worker never answered (``u<n>``) held: a removal does not
    stop that deploy, which may still create its container, so only the
    worker's answer (release_pending_identities) or main._settle_pending_identities
    ends them (delete_worker retires them too).
    """
    # Backup files are a record of what was made, not an id a copy runs with.
    sql = (
        "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') "
        "WHERE slug = ? AND status = 'active' AND kind != 'backup'"
    )
    args: list[Any] = [slug]
    if worker_id is not None:
        sql += " AND worker_id = ?"
        args.append(worker_id)
    if instances is not None:
        names = [str(i) for i in instances]
        if not names:
            return
        sql += f" AND instance IN ({', '.join('?' for _ in names)})"
        args.extend(names)
    elif proxied:
        sql += " AND instance LIKE 'p%'"
    else:
        sql += f" AND instance NOT LIKE 'p%' AND instance NOT LIKE '{PENDING_COPY_PREFIX}%'"
    await db.execute(sql, args)


async def _deploy_records(db: Any, slug: str, worker_id: int | None = None) -> list[tuple[int, dict[str, Any]]]:
    """The deploy record of ``slug`` on each worker that still exists (``worker_id``'s alone, when given).

    The per-worker records, and, for a deployment from before them, the
    fleet-wide row's spec for the box that runs its container. A deleted box's
    records stay behind, but its ids were retired with it: they must neither
    count as running nor come back after the owner forgot them.
    """
    sql = "SELECT worker_id, spec_encrypted FROM deployment_specs WHERE slug = ? AND worker_id IN (SELECT id FROM workers)"
    args: tuple[Any, ...] = (slug,)
    if worker_id is not None:
        sql += " AND worker_id = ?"
        args = (slug, worker_id)
    cursor = await db.execute(sql, args)
    records = [
        (int(row["worker_id"]), _decode_spec(row["spec_encrypted"] or "", slug) or {})
        for row in await cursor.fetchall()
    ]
    legacy = await _legacy_deployment_spec(db, slug)
    if legacy and legacy[0] not in {wid for wid, _ in records} and worker_id in (None, legacy[0]):
        records.append(legacy)
    return records


async def _retire_identities(db: Any, slug: str, worker_id: int | None) -> None:
    """On removal: retire the on-box copies' rows, keeping what the deploy records hold.

    A deployment recorded before the ledger existed has no row, only its spec.
    Its identifier values go in as retired before that spec is deleted, so the
    first removal after an upgrade does not forget them either.
    """
    keys = _identity_keys(slug)
    if keys:
        for wid, spec in await _deploy_records(db, slug, worker_id):
            env = spec.get("env") or {}
            if not isinstance(env, dict):
                continue
            # A raw deploy of one copy records that copy's spec: keep it on that copy.
            instance = str(spec_copy_number(spec))
            for key in keys:
                value = _identity_value(env.get(key))
                if not value:
                    continue
                if await _find_identity_row(db, slug, wid, instance, key, value, status="active") is not None:
                    continue
                if await _find_identity_row(db, slug, wid, instance, key, value, status="retired") is not None:
                    continue
                await db.execute(
                    "INSERT INTO device_identities "
                    "(slug, worker_id, instance, kind, name, value_encrypted, source, status, retired_at) "
                    "VALUES (?, ?, ?, 'env', ?, ?, 'deploy', 'retired', datetime('now'))",
                    (slug, wid, instance, key, encrypt_value(value)),
                )
    await _retire_identity_rows(db, slug, worker_id)


def spec_copy_number(spec: Mapping[str, Any]) -> int:
    """The copy a deploy spec names (``instance``): 1 when it names none or none readable."""
    raw = spec.get("instance") or 1
    if isinstance(raw, float) and not raw.is_integer():
        return 1
    try:
        copy = int(raw)
    except (TypeError, ValueError, OverflowError):
        return 1
    return copy if copy > 0 else 1


async def list_identities() -> list[dict[str, Any]]:
    """Every ledger row, newest first, with its value decrypted (``value``).

    Owner-only data: the caller masks it. A row whose value cannot be decrypted
    (the encryption key changed) comes back with ``value`` "".
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, slug, worker_id, instance, kind, name, value_encrypted, source, status, "
            "first_seen, last_seen, retired_at, (julianday('now') - julianday(last_seen)) * 86400 AS age "
            "FROM device_identities ORDER BY status, slug, worker_id, instance, id DESC"
        )
        rows = [dict(r) for r in await cursor.fetchall()]
    finally:
        await db.close()
    for row in rows:
        row["value"] = decrypt_value(row.pop("value_encrypted") or "")
    return rows


async def get_identity(identity_id: int) -> dict[str, Any] | None:
    for row in await list_identities():
        if row["id"] == identity_id:
            return row
    return None


async def delete_identity(identity_id: int) -> bool:
    """Delete one row (the owner's "forget"): a retired one, one a node reported, a backup file's, or an unconfirmed hold.

    An active row CashPilot deployed with is never deleted: the shared-id check
    reads it. One the owner typed in (add_manual_identity) is theirs to drop. A node-reported row is only shown, so the owner may drop it while
    its node runs; the next read brings it back if the node still says so. A
    backup row records a file, never an id a copy runs with; one still
    'pending' is the hold of a restore the worker never answered, which may
    still finish (settle_backup then needs the row), so it waits as long as a
    deploy's hold. The hold of a deploy the worker never answered (``u<n>``) may never be proven
    or run out on its own (a worker with no deploy deadline, a catalog that no
    longer marks the key), so the owner may end it, but only once it is older
    than PENDING_IDENTITY_SECONDS. Before that the worker may still create the
    container with it, and no deploy record holds the id to bring it back, so
    a second box could take it without the shared-id check asking.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "DELETE FROM device_identities WHERE id = ? AND (status = 'retired' OR kind IN ('node', 'manual') "
            "OR (kind = 'backup' AND COALESCE(source, '') != 'pending') "
            f"OR ((instance LIKE '{PENDING_COPY_PREFIX}%' OR kind = 'backup') AND last_seen <= datetime('now', ?)))",
            (identity_id, f"-{PENDING_IDENTITY_SECONDS} seconds"),
        )
        await db.commit()
        return (cursor.rowcount or 0) > 0
    finally:
        await db.close()


#: What an id the owner types in may look like: a plain token, as a node's is,
#: up to IDENTITY_VALUE_MAX. UUIDs, hex, 0x addresses and device names without
#: spaces fit; markup, spaces and line breaks do not.
_MANUAL_IDENTITY = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:@+=/-]*")

#: The field name the owner gives a typed-in id: short words, nothing else.
_MANUAL_LABEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9 _.:-]{0,63}")


def manual_identity_error(label: str, value: str) -> str | None:
    """Why ``label`` and ``value`` cannot be an id the owner types in, or None when they can."""
    if not _MANUAL_LABEL.fullmatch(label):
        return t("api.field_name_must_1_64")
    if len(value) > IDENTITY_VALUE_MAX or not _MANUAL_IDENTITY.fullmatch(value):
        return t("api.id_must_one_word_up", identity_value_max=IDENTITY_VALUE_MAX)
    return None


async def add_manual_identity(slug: str, worker_id: int, instance: str, name: str, value: str) -> int | None:
    """Keep an id the owner typed in (``kind``, ``source`` and ``status`` 'manual'). Returns its row id.

    No box is known to run it, so it is never active: the shared-id check
    (identity_in_use), the retirements and the heartbeat repairs read only
    ``kind`` 'env' rows and never see it. The deploy form offers it only when
    the owner asks for an earlier id of that field. Returns None, keeping
    nothing, when that service, box and copy already have this id under this
    name (letter case ignored), or when manual_identity_error refuses it.
    """
    if manual_identity_error(name, value):
        return None
    # One step, as record_identities: two clicks at once must not both insert.
    DB_DIR.mkdir(parents=True, exist_ok=True)
    async with aiosqlite.connect(str(DB_PATH), timeout=30) as db:
        db.row_factory = aiosqlite.Row
        await db.execute("BEGIN IMMEDIATE")
        try:
            cursor = await db.execute(
                "SELECT value_encrypted FROM device_identities WHERE slug = ? AND worker_id = ? AND instance = ? "
                "AND name = ? AND kind IN ('env', 'manual')",
                (slug, worker_id, instance, name),
            )
            if any(decrypt_value(r["value_encrypted"]).casefold() == value.casefold() for r in await cursor.fetchall()):
                await db.rollback()
                return None
            cursor = await db.execute(
                "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source, status) "
                "VALUES (?, ?, ?, 'manual', ?, ?, 'manual', 'manual')",
                (slug, worker_id, instance, name, encrypt_value(value)),
            )
            row_id = int(cursor.lastrowid or 0)
            await db.commit()
        except BaseException:
            await db.rollback()
            raise
    return row_id


async def identity_in_use(slug: str, name: str, value: str, *, except_worker: int | None = None) -> list[int]:
    """The workers that run ``slug`` with ``name`` = ``value`` now, other than ``except_worker``.

    From the ledger's active rows (every copy, proxied ones too) and from the
    deploy records (deployments from before the ledger). Deleting a worker
    retires its rows, so a deleted box no longer counts: the owner said it is
    gone, and its ids are what the replacement box should reuse; a row a deploy
    wrote after the delete does not count either. Letter case is ignored: a
    UUID copied from a dashboard in capitals is the same device.
    """
    value = _identity_value(value).casefold()
    if not value:
        return []
    found: set[int] = set()
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT worker_id, value_encrypted FROM device_identities "
            "WHERE slug = ? AND name = ? AND kind = 'env' AND status = 'active' AND worker_id IN (SELECT id FROM workers)",
            (slug, name),
        )
        for row in await cursor.fetchall():
            if decrypt_value(row["value_encrypted"]).casefold() == value:
                found.add(int(row["worker_id"]))
        for wid, spec in await _deploy_records(db, slug):
            env = spec.get("env") or {}
            if isinstance(env, dict) and _identity_value(env.get(name)).casefold() == value:
                found.add(wid)
    finally:
        await db.close()
    found.discard(except_worker if except_worker is not None else -1)
    return sorted(found)


#: What a node identity a worker reports may look like to be kept: a plain
#: token (Mysterium's 0x address is one). Anything else is left out.
_NODE_IDENTITY = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}")

#: Highest copy number a node row may carry. The value and the copy come from
#: the worker, and through it from inside the node container, so both are capped.
NODE_IDENTITY_MAX_COPY = 32

#: Most retired node rows kept per service and box. A node whose identity keeps
#: changing (a hostile image can report a new one every read) pushes out the
#: oldest retired ones instead of growing the table: these rows are only shown,
#: never offered for reuse.
NODE_IDENTITY_KEEP_RETIRED = 4


async def record_node_identity(slug: str, worker_id: int, value: str, instance: Any = 1) -> bool:
    """Keep the node identity one copy reported (``kind`` 'node', ``source`` 'node').

    One active row per (service, box, copy): a new value retires the copy's
    previous one, and at most ``NODE_IDENTITY_KEEP_RETIRED`` retired rows stay
    per service and box. Returns False, keeping nothing, for a value that is not
    a plain token or a copy number out of range.
    """
    value = str(value or "").strip()
    if not _NODE_IDENTITY.fullmatch(value):
        return False
    try:
        copy = int(instance)
    except (TypeError, ValueError):
        return False
    if not 1 <= copy <= NODE_IDENTITY_MAX_COPY:
        return False
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, value_encrypted, status FROM device_identities "
            "WHERE slug = ? AND worker_id = ? AND instance = ? AND kind = 'node' ORDER BY id DESC",
            (slug, worker_id, str(copy)),
        )
        rows = await cursor.fetchall()
        match = next((r for r in rows if decrypt_value(r["value_encrypted"]).lower() == value.lower()), None)
        await db.execute(
            "UPDATE device_identities SET status = 'retired', retired_at = datetime('now') "
            "WHERE slug = ? AND worker_id = ? AND instance = ? AND kind = 'node' AND status = 'active' AND id != ?",
            (slug, worker_id, str(copy), match["id"] if match else -1),
        )
        if match is not None:
            await db.execute(
                "UPDATE device_identities SET status = 'active', retired_at = NULL, last_seen = datetime('now') "
                "WHERE id = ?",
                (match["id"],),
            )
        else:
            await db.execute(
                "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source) "
                "VALUES (?, ?, ?, 'node', 'node identity', ?, 'node')",
                (slug, worker_id, str(copy), encrypt_value(value)),
            )
        await db.execute(
            "DELETE FROM device_identities WHERE id IN ("
            "SELECT id FROM device_identities WHERE slug = ? AND worker_id = ? AND kind = 'node' "
            "AND status = 'retired' ORDER BY retired_at DESC, id DESC LIMIT -1 OFFSET ?)",
            (slug, worker_id, NODE_IDENTITY_KEEP_RETIRED),
        )
        await db.commit()
        return True
    finally:
        await db.close()


_SHA256 = re.compile(r"[0-9a-f]{64}")


#: ``name`` of a backup row whose origin is not known (none is written since every row gets one).
_BACKUP_NO_ORIGIN = "backup file"


def _backup_new_origin(worker_id: int) -> str:
    """A lineage of its own for a file nothing links yet. The ':' in it never matches a backup_origin."""
    return f"state:{int(worker_id)}:file:{secrets.token_hex(8)}"


def backup_origin(worker_id: int, state_id: Any) -> str | None:
    """The origin of a file exported from ``worker_id`` with this state fingerprint, or None.

    Every export seals with a fresh salt and nonce, so two files of one node
    share no hash. They share the volume they were read from, which the
    worker's state fingerprint names (orchestrator.state_id).
    """
    if not isinstance(state_id, str) or not state_id or ":" in state_id or any(c.isspace() for c in state_id):
        return None
    return f"state:{int(worker_id)}:{state_id}"


def _backup_name(origin: str | None, here: str | None) -> str:
    """``name`` of a backup row: its lineage origin, then the volume it names on its own box, space-separated."""
    if here:
        return f"{origin or here} {here}"
    return origin or _BACKUP_NO_ORIGIN


def _backup_parse(name: Any, source: Any) -> tuple[str | None, str | None]:
    """(origin, here) from a backup row's ``name``. A row written as its origin alone names no volume."""
    parts = str(name or "").split(" ")
    origin = parts[0] if parts[0].startswith("state:") else None
    if len(parts) == 2 and parts[1].startswith("state:"):
        return origin, parts[1]
    return origin, None


async def record_backup(
    slug: str,
    worker_id: int,
    sha256: str,
    source: str = "export",
    origin: str | None = None,
    here: str | None = None,
) -> int:
    """Keep the SHA-256 of a backup file this CashPilot made (``kind`` 'backup', issue #741). Returns the row id.

    ``source`` is 'export' for a file downloaded from ``worker_id``, 'restore'
    for one restored onto it, and 'pending' for a restore sent there whose
    outcome is not known yet (the worker may still finish it). ``origin`` is
    the node's lineage: the backup_origin of the first export of that node,
    kept by every later file and restore of it however often it moved (see
    backup_lineage), so one node has one origin. ``here`` is the volume the
    row is about on its own box (backup_origin of ``worker_id``): the one an
    export was read from, the one a restore created. Both are kept in
    ``name``. A restore looks a file up here: one this CashPilot made, or
    already restored, needs no typed confirmation, and the boxes listed for
    its origin are where its identity may run. A row with neither starts a
    lineage of its own, so a later file of the same node can still join it.
    """
    sha256 = str(sha256 or "").lower()
    if not _SHA256.fullmatch(sha256) or source not in ("export", "restore", "pending"):
        raise ValueError(t("err.database.not_backup_hash"))
    origin = origin or here or _backup_new_origin(worker_id)
    db = await _get_db()
    try:
        cursor = await db.execute(
            "INSERT INTO device_identities (slug, worker_id, instance, kind, name, value_encrypted, source) "
            "VALUES (?, ?, '1', 'backup', ?, ?, ?)",
            (slug, worker_id, _backup_name(origin, here), encrypt_value(sha256), source),
        )
        await db.commit()
        return int(cursor.lastrowid or 0)
    finally:
        await db.close()


async def backup_lineage(slug: str, worker_id: int, here: str | None) -> str | None:
    """The origin of the node ``worker_id`` runs on volume ``here``, when a restore or an export already named it.

    An export from a box whose node came from a restore is a file of that
    restored node: it takes the restore's origin, not a new one, so every file
    of a node stays linked however many times it moved. When the volume is not
    known on one side, the newest row of that box counts (an export, a restore
    or one still 'pending'): the box runs that node, or one made since that no
    file names yet. Joining the newest lineage can only hold more boxes, never
    split one node across two lineages. Not when both volumes are known and
    differ: the box runs a node made since. None when the ledger knows nothing
    of that volume.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT worker_id, source, name FROM device_identities WHERE kind = 'backup' AND slug = ? ORDER BY id",
            (slug,),
        )
        rows = await cursor.fetchall()
    finally:
        await db.close()
    newest: tuple[str, str | None] | None = None
    for row in rows:
        origin, at = _backup_parse(row["name"], row["source"])
        if not origin:
            continue
        if here and at == here:
            return origin
        if int(row["worker_id"]) == int(worker_id):
            newest = (origin, at)
    if newest is not None and (newest[1] is None or here is None):
        return newest[0]
    return None


async def settle_backup(row_id: int, applied: bool, here: str | None = None) -> None:
    """A 'pending' restore row once its outcome is known: 'restore' when it happened, gone when it did not.

    ``here`` is the volume the restore created (backup_origin of its box). A
    file with no origin starts its lineage there.
    """
    db = await _get_db()
    try:
        if applied:
            cursor = await db.execute(
                "SELECT name FROM device_identities WHERE id = ? AND kind = 'backup' AND source = 'pending'",
                (row_id,),
            )
            row = await cursor.fetchone()
            origin = _backup_parse(row["name"], "pending")[0] if row else None
            await db.execute(
                "UPDATE device_identities SET source = 'restore', name = ?, last_seen = datetime('now') "
                "WHERE id = ? AND kind = 'backup' AND source = 'pending'",
                (_backup_name(origin, here), row_id),
            )
        else:
            await db.execute(
                "DELETE FROM device_identities WHERE id = ? AND kind = 'backup' AND source = 'pending'", (row_id,)
            )
        await db.commit()
    finally:
        await db.close()


async def backup_records(
    sha256: str | None, slug: str | None = None, origins: set[str] | None = None
) -> list[dict[str, Any]]:
    """Ledger rows for this backup file, and with ``slug`` and ``origins`` for every file of those origins.

    Each row: ``id``, ``slug``, ``worker_id``, ``source``, ``origin`` (None
    when not known), ``here`` (the volume it names on its box, None when not
    known), ``first_seen``, ``last_seen`` (when the row was last written, the
    restore's outcome for a settled one), ``file`` (True for this file's own rows).
    Oldest first.
    """
    sha256 = str(sha256 or "").lower()
    origins = origins or set()
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT id, slug, worker_id, source, name, first_seen, last_seen, value_encrypted FROM device_identities "
            "WHERE kind = 'backup' ORDER BY id"
        )
        rows = await cursor.fetchall()
    finally:
        await db.close()
    out = []
    for row in rows:
        origin, here = _backup_parse(row["name"], row["source"])
        own = bool(sha256) and decrypt_value(row["value_encrypted"] or "") == sha256
        if own or (origin is not None and origin in origins and row["slug"] == slug):
            out.append(
                {
                    **{k: row[k] for k in ("id", "slug", "worker_id", "source", "first_seen", "last_seen")},
                    "origin": origin,
                    "here": here,
                    "file": own,
                }
            )
    return out


async def identity_backfill_specs() -> list[dict[str, Any]]:
    """The deploy records the identity ledger has no active row for, decoded.

    One dict per (slug, worker) with ``slug``, ``worker_id``, ``spec`` and
    ``instances``: the active row instances the ledger already holds for that
    pair (empty for a deployment from before the ledger). Only existing workers.
    """
    db = await _get_db()
    try:
        cursor = await db.execute(
            "SELECT slug, worker_id, spec_encrypted FROM deployment_specs WHERE worker_id IN (SELECT id FROM workers)"
        )
        specs: dict[tuple[str, int], dict[str, Any]] = {}
        for row in await cursor.fetchall():
            spec = _decode_spec(row["spec_encrypted"] or "", row["slug"])
            if spec:
                specs[(row["slug"], int(row["worker_id"]))] = spec
        # A deployment from before per-worker specs: its fleet-wide row, for the
        # box that runs the container it recorded.
        cursor = await db.execute("SELECT slug FROM deployments")
        for (slug,) in await cursor.fetchall():
            legacy = await _legacy_deployment_spec(db, slug)
            if legacy:
                specs.setdefault((slug, legacy[0]), legacy[1])
        cursor = await db.execute(
            "SELECT slug, worker_id, instance FROM device_identities WHERE kind = 'env' AND status = 'active'"
        )
        active: dict[tuple[str, int], set[str]] = {}
        for row in await cursor.fetchall():
            active.setdefault((row["slug"], int(row["worker_id"])), set()).add(str(row["instance"]))
    finally:
        await db.close()
    return [
        {"slug": key[0], "worker_id": key[1], "spec": spec, "instances": active.get(key, set())}
        for key, spec in specs.items()
    ]
