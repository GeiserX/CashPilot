"""Earner credentials outside Docker's container config (CASHPILOT_EARNER_SECRETS=file).

Docker keeps a container's environment and command line in its config, so
``docker inspect``, a backup of /var/lib/docker/containers and any tool that
holds the Docker socket show every earner password in plain text. With this
mode on, the worker creates a catalog earner without the values of its secret
variables (``secret: true`` in its catalog entry):

* its environment has no secret variable, and its command line carries
  ``${NAME}`` where the catalog put a secret (Honeygain's ``-pass``);
* a volume of its own, ``cashpilot-secret-<id>``, is mounted at
  ``/run/cashpilot-secret``, the one folder the socket proxy lets the worker
  write into a container. Between create and start the worker puts two files
  there with put_archive: ``env`` (the secret variables) and ``cashpilot-env``
  (a static program, app/shim/cashpilot-env.c);
* the entrypoint is ``cashpilot-env`` and the arguments are the earner's own
  entrypoint and command. It sets the variables, fills each ``${NAME}`` in the
  arguments and execs the earner. No shell is needed, so it works in any image.

``docker restart`` and a reboot run the same entrypoint again, and the volume
keeps the files, so nothing changes there. The volume goes with the container
(remove_volume). What this does not do: root on the host still reads the
values from ``/proc/<pid>/environ`` and from the volume on disk, and any
client with the Docker API can still read the file through ``docker cp`` (the
archive endpoint) or ``docker exec``. It keeps them out of ``docker inspect``,
the container config and every copy of that config.

Which mode a worker runs in (resolve()):

* ``CASHPILOT_EARNER_SECRETS=file`` or ``=env``: that, always.
* Unset: ``file`` on a new install, the same rule the LAN fence uses
  (``env`` also deletes the record below, so unsetting it later keeps ``env``
  while an earner keeps a password in Docker's config). The
  worker writes /data/.earner_secrets_file the first time it resolves to
  ``file``, and from then on keeps it. A worker with no earner whose
  credentials sit in Docker's config counts as new. An upgraded worker with
  such earners stays on ``env`` until the owner switches it from Settings
  (enable()), which writes the same file; the dashboard then redeploys each
  earner. Deleting the file, with no such earner left, changes nothing.

A service can opt out with ``docker.secrets_in_file: false`` in its catalog
entry. Custom services always keep the plain environment.
"""

from __future__ import annotations

import io
import logging
import os
import shlex
import tarfile
import time
import uuid
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

logger = logging.getLogger(__name__)

#: The worker's setting: "file" turns this on, any other value leaves it off,
#: and no value lets the worker choose (resolve()).
MODE_ENV = "CASHPILOT_EARNER_SECRETS"
MODE_FILE = "file"
MODE_ENV_VALUE = "env"

#: Written in the worker's /data once it runs in ``file`` without the setting:
#: a new install, or the owner's switch. Its presence keeps the worker there.
FILE_MARKER = Path(os.getenv("CASHPILOT_DATA_DIR", "/data")) / ".earner_secrets_file"

#: Where the mode came from: the setting, or the worker's own choice.
SOURCE_SETTING = "setting"
SOURCE_DEFAULT = "default"

#: What resolve() last decided without the setting; None until it ran.
_resolved: str | None = None


class SwitchRefused(Exception):
    """The switch to ``file`` cannot be made here; the message says what to do."""


#: The folder in the earner. The socket proxy's container_archive rule allows
#: writes here and nowhere else (app/socket_policy.py), the tunnel sidecar's too.
SECRET_DIR = "/run/cashpilot-secret"
SHIM_NAME = "cashpilot-env"
SHIM_PATH = f"{SECRET_DIR}/{SHIM_NAME}"
ENV_NAME = "env"

#: The shim in the worker image (Dockerfile.worker builds it).
SHIM_BINARY = Path(os.getenv("CASHPILOT_SHIM_BINARY", "/usr/local/lib/cashpilot/cashpilot-env"))

#: On the earner: the names (never the values) of the variables kept in the file.
LABEL_KEYS = "cashpilot.secret-env"
#: On the earner: how many leading arguments were its own entrypoint, so the
#: shape the UI compares with the catalog (orchestrator._shape) is the earner's.
LABEL_ENTRYPOINT_LEN = "cashpilot.secret-env-entrypoint"
#: On the volume: the container it belongs to.
VOLUME_LABEL = "cashpilot.secret-env-for"
VOLUME_PREFIX = "cashpilot-secret-"


def setting() -> str | None:
    """The owner's CASHPILOT_EARNER_SECRETS, as "file" or "env", or None when it is not set."""
    value = os.getenv("CASHPILOT_EARNER_SECRETS", "").strip().lower()
    if not value:
        return None
    return MODE_FILE if value == MODE_FILE else MODE_ENV_VALUE


def source() -> str:
    """The mode's origin: "setting" when CASHPILOT_EARNER_SECRETS decides it, else "default"."""
    return SOURCE_SETTING if setting() is not None else SOURCE_DEFAULT


def _remembered() -> bool:
    try:
        return FILE_MARKER.is_file()
    except OSError:
        return False


def _remember() -> None:
    """Record ``file`` in /data. Raises OSError: the switch must not claim a mode it will lose."""
    if not FILE_MARKER.is_file():
        FILE_MARKER.parent.mkdir(parents=True, exist_ok=True)
        FILE_MARKER.write_text("file\n")


def mode() -> str:
    """This worker's mode, as resolve() last decided it. Never calls Docker."""
    chosen = setting()
    if chosen is not None:
        return chosen
    if _remembered():
        return MODE_FILE
    return _resolved or MODE_ENV_VALUE


def in_config(attrs: dict[str, Any], service_of: Any) -> bool:
    """Whether a managed container keeps a catalog secret in Docker's config, from its attrs."""
    config = attrs.get("Config") if isinstance(attrs.get("Config"), dict) else {}
    labels = config.get("Labels") if isinstance(config.get("Labels"), dict) else {}
    from app.constants import LABEL_SERVICE

    slug = str(labels.get(LABEL_SERVICE) or "")
    if not slug or is_shimmed(attrs):
        return False
    service = service_of(slug) if service_of else None
    if not covers(service, slug):
        return False
    keys = set(secret_keys(service))
    # An optional secret left blank is no credential: plan() would not move it either.
    for item in config.get("Env") or []:
        key, _, value = str(item).partition("=")
        if key in keys and value:
            return True
    return False


def _forget() -> None:
    try:
        FILE_MARKER.unlink(missing_ok=True)
    except OSError as exc:
        logger.warning("Could not remove %s (%s).", FILE_MARKER, exc)


def decided() -> bool:
    """Whether the mode is settled without looking at the earners: the setting, or ``file`` on record.

    CASHPILOT_EARNER_SECRETS=env also deletes the record, as the LAN fence's
    ``off`` does, so removing the setting later does not bring ``file`` back
    while an earner keeps a password in Docker's config. With none, nothing is
    left to protect, and the worker counts as new again.
    """
    chosen = setting()
    if chosen == MODE_ENV_VALUE:
        _forget()
    return chosen is not None or _remembered()


def resolve(containers: list[Any], service_of: Any) -> str:
    """Decide the mode with no setting, from the managed containers. Returns mode().

    ``file`` when no container keeps a catalog secret in Docker's config (a
    new install, or one whose earners are all in files already), and the
    choice is written to /data so it holds once earners exist. ``env``
    otherwise: an upgraded install keeps what it has until the owner switches.
    """
    global _resolved
    if decided():
        return mode()
    legacy = any(
        in_config(c.attrs if isinstance(getattr(c, "attrs", None), dict) else {}, service_of) for c in containers
    )
    if legacy:
        _resolved = MODE_ENV_VALUE
        return mode()
    try:
        _remember()
    except OSError as exc:
        logger.warning(
            "Could not record the earner credentials mode in %s (%s). Make /data writable: until then this worker "
            "would go back to keeping credentials in Docker's config once it has earners.",
            FILE_MARKER,
            exc,
        )
    _resolved = MODE_FILE
    return mode()


def switch_to_file() -> None:
    """The owner's one-click switch on an upgraded worker. Raises SwitchRefused or OSError."""
    global _resolved
    chosen = setting()
    if chosen == MODE_FILE:
        return
    if chosen is not None:
        raise SwitchRefused(
            f"This worker has {MODE_ENV}={os.getenv(MODE_ENV, '').strip()}. Remove that setting and recreate the "
            "worker's container (docker compose up -d), or set it to file, then try again."
        )
    if not shim_available():
        raise SwitchRefused(
            f"This worker image has no {SHIM_BINARY}, so it cannot keep credentials in a file. Update the worker first."
        )
    _remember()
    _resolved = MODE_FILE


def shim_available() -> bool:
    """Whether the start program is there; a path that cannot be checked counts as missing."""
    try:
        return SHIM_BINARY.is_file()
    except OSError:
        return False


@dataclass
class Plan:
    """How one earner is created with its secrets in the file."""

    env: dict[str, str]
    entrypoint: list[str]
    command: list[str]
    keys: list[str]
    entrypoint_len: int
    files: dict[str, bytes] = field(repr=False)
    uid: int
    mode: int
    volume: str

    def labels(self) -> dict[str, str]:
        return {LABEL_KEYS: ",".join(self.keys), LABEL_ENTRYPOINT_LEN: str(self.entrypoint_len)}


def secret_keys(service: dict[str, Any] | None) -> list[str]:
    """The catalog's secret variables of a service, in catalog order."""
    docker_conf = (service or {}).get("docker") or {}
    return [
        str(var["key"])
        for var in docker_conf.get("env") or []
        if isinstance(var, dict) and var.get("key") and var.get("secret")
    ]


def covers(service: dict[str, Any] | None, slug: str) -> bool:
    """Whether this mode applies to the service at all: a catalog entry with a secret, not opted out."""
    if not service or slug.startswith("custom-"):
        return False
    if ((service.get("docker") or {}).get("secrets_in_file")) is False:
        return False
    return bool(secret_keys(service))


def _owner(user: str) -> tuple[int, int]:
    """The env file's owner and mode for the image's user.

    Root in the earner has no CAP_DAC_OVERRIDE (every capability is dropped),
    so the file must belong to the user that reads it. A user given by name
    cannot be resolved without the image's /etc/passwd: the file is then
    readable by every user in the container, which only runs the earner.
    """
    name = (user or "").split(":", 1)[0].strip()
    if name in ("", "root", "0"):
        return 0, 0o400
    if name.isdigit():
        return int(name), 0o400
    return 0, 0o444


def _hide(token: str, values: dict[str, str]) -> str:
    """``token`` with each secret value replaced by ``${NAME}``, in one pass.

    Longest value first at each position, and a placeholder once written is
    never searched again, so the shim's one pass gives back exactly ``token``.
    """
    ordered = sorted(((v, k) for k, v in values.items() if v), key=lambda item: len(item[0]), reverse=True)
    out: list[str] = []
    i = 0
    while i < len(token):
        for value, key in ordered:
            if token.startswith(value, i):
                out.append("${" + key + "}")
                i += len(value)
                break
        else:
            out.append(token[i])
            i += 1
    return "".join(out)


def plan(
    slug: str,
    service: dict[str, Any] | None,
    env: dict[str, str],
    command: str | None,
    entrypoint: list[str] | None,
    image_config: dict[str, Any],
    user: str | None = None,
) -> Plan | None:
    """The plan for this earner, or None to create it as before (mode off, nothing secret, or it cannot be done).

    Never raises: the deploy calls it after the old container is stopped and
    before its rollback begins, so a failure here would leave the old earner down.
    """
    if mode() != MODE_FILE or not covers(service, slug):
        return None
    keys = [key for key in secret_keys(service) if str(env.get(key) or "")]
    if not keys:
        return None
    if not shim_available():
        logger.warning(
            "%s=file is set, but %s is missing from this worker image; %s keeps its credentials in its environment",
            MODE_ENV,
            SHIM_BINARY,
            slug,
        )
        return None
    try:
        shim = SHIM_BINARY.read_bytes()
    except OSError as exc:
        logger.warning("%s could not be read (%s); %s keeps its credentials in its environment", SHIM_BINARY, exc, slug)
        return None
    values = {key: str(env[key]) for key in keys}
    for value in values.values():
        if "\0" in value:
            logger.warning("A credential of %s holds a NUL byte; it keeps its credentials in its environment", slug)
            return None
    for key, other in env.items():
        if key not in values and any(value in str(other) for value in values.values()):
            # Another variable carries the secret: Docker would keep it after all.
            logger.warning("A variable of %s holds a credential; it keeps its credentials in its environment", slug)
            return None

    base = [str(p) for p in entrypoint] if entrypoint else [str(p) for p in image_config.get("Entrypoint") or []]
    if entrypoint and base == [""]:
        # [""] clears the image's entrypoint, so nothing precedes the command.
        base = []
    # Docker drops the image's CMD when the entrypoint is set on create.
    image_cmd = [] if entrypoint else [str(p) for p in image_config.get("Cmd") or []]
    try:
        tokens = shlex.split(command) if command else image_cmd
    except ValueError:
        # Docker splits it the same way and refuses it, inside the deploy's rollback.
        logger.warning("The command of %s cannot be split; it keeps its credentials in its environment", slug)
        return None
    for token in [*base, *tokens]:
        if any("${" + key + "}" in token for key in keys):
            # The shim would fill it in, changing an argument the earner was given as written.
            logger.warning(
                "The command of %s already holds a placeholder for a credential; it keeps its credentials in its "
                "environment",
                slug,
            )
            return None
    if any(value in token for value in values.values() for token in base):
        logger.warning("The entrypoint of %s holds a credential; it keeps its credentials in its environment", slug)
        return None
    tokens = [_hide(token, values) for token in tokens]
    argv = base + tokens
    if not argv:
        logger.warning("%s has no entrypoint or command to start; it keeps its credentials in its environment", slug)
        return None

    uid, file_mode = _owner(user if user is not None else str(image_config.get("User") or ""))
    record = b"".join(f"{key}={values[key]}".encode() + b"\0" for key in keys)
    return Plan(
        env={k: v for k, v in env.items() if k not in values},
        entrypoint=[SHIM_PATH],
        command=argv,
        keys=keys,
        entrypoint_len=len(base),
        files={ENV_NAME: record, SHIM_NAME: shim},
        uid=uid,
        mode=file_mode,
        volume=f"{VOLUME_PREFIX}{uuid.uuid4().hex[:16]}",
    )


def archive(p: Plan) -> bytes:
    """The two files as a tar for put_archive: the program for anyone to run, the variables for the earner's user."""
    buf = io.BytesIO()
    now = int(time.time())
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for name, data, owner, file_mode in (
            (SHIM_NAME, p.files[SHIM_NAME], 0, 0o555),
            (ENV_NAME, p.files[ENV_NAME], p.uid, p.mode),
        ):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = file_mode
            info.uid = info.gid = owner
            info.mtime = now
            tar.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def create_volume(client: Any, p: Plan, container_name: str) -> None:
    client.volumes.create(name=p.volume, labels={VOLUME_LABEL: container_name})


def mount(p: Plan) -> Any:
    from docker.types import Mount

    return Mount(SECRET_DIR, p.volume, type="volume")


def provision(container: Any, p: Plan) -> None:
    """Write the files into the created, not yet started, earner. Raises when Docker refuses.

    Always as RuntimeError, even when Docker gave no answer: the earner was never
    started, so the deploy must roll back at once, not wait for a start that
    was never asked for.
    """
    try:
        taken = container.put_archive(SECRET_DIR, archive(p))
    except Exception as exc:  # noqa: BLE001 - a timeout or a refusal: either way it did not start
        raise RuntimeError(f"Docker did not take the credentials file ({type(exc).__name__})") from exc
    if not taken:
        raise RuntimeError("Docker did not take the credentials file")


def volume_of(container: Any) -> str | None:
    """The name of a container's secret volume, or None."""
    attrs = container.attrs if isinstance(getattr(container, "attrs", None), dict) else {}
    for m in attrs.get("Mounts") or []:
        if (
            isinstance(m, dict)
            and m.get("Destination") == SECRET_DIR
            and str(m.get("Name") or "").startswith(VOLUME_PREFIX)
        ):
            return str(m["Name"])
    return None


def remove_volume(client: Any, name: str | None) -> None:
    """Remove a secret volume once no container uses it; a failure only leaves it behind, logged."""
    if not name:
        return
    try:
        client.volumes.get(name).remove()
    except Exception as exc:  # noqa: BLE001 - in use by a clone, or already gone
        logger.info("Left a credentials volume behind: %s", type(exc).__name__)


def is_shimmed(attrs: dict[str, Any]) -> bool:
    config = attrs.get("Config") if isinstance(attrs.get("Config"), dict) else {}
    return (config.get("Entrypoint") or []) == [SHIM_PATH] and LABEL_KEYS in (config.get("Labels") or {})


def logical_view(attrs: dict[str, Any]) -> tuple[list[str] | None, list[str]]:
    """The earner's own entrypoint and the secret keys of a shimmed container, for its shape."""
    config = attrs.get("Config") if isinstance(attrs.get("Config"), dict) else {}
    labels = config.get("Labels") or {}
    try:
        n = int(labels.get(LABEL_ENTRYPOINT_LEN) or 0)
    except ValueError:
        n = 0
    cmd = [str(p) for p in config.get("Cmd") or []]
    keys = [k for k in str(labels.get(LABEL_KEYS) or "").split(",") if k]
    return (cmd[:n] or None), keys
