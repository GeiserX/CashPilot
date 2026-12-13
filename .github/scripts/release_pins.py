"""Move the install files' image pins to a release, before and after its tag.

    release_pins.py bump <tag> <file>...   move every drumsergio/cashpilot(-worker):X.Y
                                           pin in the files to the tag's series. When
                                           docker-compose.worker.yml is among them, move
                                           its hash in scripts/cashpilot-vm with it.
    release_pins.py tag-commit <tag>       on HEAD, the commit the images were built from,
                                           make the commit the tag goes on, then the commit
                                           main gets. Writes build=, tag= and main= to
                                           $GITHUB_OUTPUT (or prints them).

Why two commits. A tag's docker-compose.yml used to pin the PREVIOUS series:
the pins moved on main only after the tag (CashPilot-9fg), so v3.6.0's own
compose file installed 3.5. The tag commit now carries the pins of the files
people install from, docker-compose.yml, docker-compose.fleet.yml and the
Unraid templates.

docker-compose.worker.yml and scripts/cashpilot-vm stay as built in the tag.
The UI image bakes scripts/cashpilot-vm and shows a command that downloads
the script from the tag and checks it against the baked sha256
(app/layer_scripts.py). The script in turn pins docker-compose.worker.yml at
the tag by hash. Moving either one in the tag commit would break the Secure VM
install for that release. So they move in a second commit on top, for main
only, as they did before.

Both commits are deterministic: same author, same dates (the build commit's),
same message. A re-run of the publish job makes the same SHAs, so it finds
its own tag on the remote instead of a "moved" one.
"""

from __future__ import annotations

import hashlib
import os
import re
import subprocess
import sys
from pathlib import Path

#: The same pattern as the "Bump the example compose pins" step in release.yml.
PIN = re.compile(r"(drumsergio/cashpilot(?:-worker)?):([0-9]+\.[0-9]+)")
VERSION = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
#: The files a user installs from: pinned in the tag commit itself.
TAG_FILES = ("docker-compose.yml", "docker-compose.fleet.yml")
UNRAID = ("unraid/cashpilot.xml", "unraid/cashpilot-worker.xml", "unraid/cashpilot-socket-proxy.xml")
#: Pinned by hash in scripts/cashpilot-vm, which the UI image bakes: main only.
WORKER_FILE = "docker-compose.worker.yml"
VM_SCRIPT = "scripts/cashpilot-vm"
VM_HASH = re.compile(r"^readonly COMPOSE_SHA256=[0-9a-f]{64}$", re.M)
BOT = ("github-actions[bot]", "github-actions[bot]@users.noreply.github.com")
TAG_SUBJECT = "chore(release): pin the install files to {tag}"
MAIN_SUBJECT = "chore(release): pin the Secure VM worker compose to {tag}"


class PinError(Exception):
    """A pin did not move as it should; nothing may be committed."""


def series(tag: str) -> str:
    match = VERSION.fullmatch(tag)
    if not match:
        raise PinError(f"not a release tag: {tag!r}")
    return f"{match[1]}.{match[2]}"


def bump(tag: str, files: list[str], root: Path = Path(".")) -> list[str]:
    """Move the pins in ``files`` to the tag's series. Returns the files it changed.

    No pin in any file is a warning, not an error: the step that calls this runs
    on a published release, and a cosmetic edit must not turn it red.
    """
    want = series(tag)
    texts = {name: (root / name).read_text(encoding="utf-8") for name in files}
    if not any(PIN.search(text) for text in texts.values()):
        print(f"::warning::found no pinned cashpilot image in {', '.join(files)}; leaving them alone")
        return []
    changed = []
    for name, text in texts.items():
        updated = PIN.sub(lambda m: f"{m[1]}:{want}", text)
        stray = {m[2] for m in PIN.finditer(updated)} - {want}
        if stray:
            raise PinError(f"{name}: a pin did not move to {want} (still on: {' '.join(sorted(stray))})")
        if updated != text:
            (root / name).write_text(updated, encoding="utf-8")
            changed.append(name)
    if WORKER_FILE in files:
        changed += _move_vm_hash(root)
    return changed


def _move_vm_hash(root: Path) -> list[str]:
    """scripts/cashpilot-vm checks docker-compose.worker.yml by hash: move the hash with the pins."""
    digest = hashlib.sha256((root / WORKER_FILE).read_bytes()).hexdigest()
    script = root / VM_SCRIPT
    text = script.read_text(encoding="utf-8")
    updated, count = VM_HASH.subn(f"readonly COMPOSE_SHA256={digest}", text)
    if count != 1:
        raise PinError(f"{VM_SCRIPT}: expected one COMPOSE_SHA256 line, found {count}")
    if updated == text:
        return []
    script.write_text(updated, encoding="utf-8")
    return [VM_SCRIPT]


def _git(*args: str, env: dict[str, str] | None = None) -> str:
    return subprocess.run(
        ["git", *args], check=True, capture_output=True, text=True, env={**os.environ, **(env or {})}
    ).stdout.strip()


def _commit(subject: str, paths: list[str], dates_from: str) -> str:
    """Commit ``paths`` on HEAD reproducibly, or return HEAD when nothing changed."""
    _git("add", "--", *paths)
    if subprocess.run(["git", "diff", "--cached", "--quiet"]).returncode == 0:
        return _git("rev-parse", "HEAD")
    date = _git("log", "-1", "--format=%cI", dates_from)
    name, email = BOT
    env = {
        "GIT_AUTHOR_NAME": name,
        "GIT_AUTHOR_EMAIL": email,
        "GIT_COMMITTER_NAME": name,
        "GIT_COMMITTER_EMAIL": email,
        "GIT_AUTHOR_DATE": date,
        "GIT_COMMITTER_DATE": date,
    }
    _git("-c", "commit.gpgsign=false", "commit", "-q", "--no-verify", "-m", subject, env=env)
    return _git("rev-parse", "HEAD")


def _pin_unraid(tag: str) -> list[str]:
    script = Path(__file__).with_name("pin-unraid.py")
    proc = subprocess.run([sys.executable, str(script), tag], capture_output=True, text=True)
    if proc.returncode != 0:
        print(f"::warning::could not pin the Unraid templates to {tag}: {proc.stderr.strip()}")
        _git("checkout", "--", *UNRAID)
        return []
    return list(UNRAID)


def tag_commit(tag: str) -> dict[str, str]:
    """Make the tag commit and the main commit on HEAD. Any failure leaves HEAD as built."""
    build = _git("rev-parse", "HEAD")
    try:
        changed = bump(tag, list(TAG_FILES)) + _pin_unraid(tag)
        tagged = _commit(TAG_SUBJECT.format(tag=tag), changed, build) if changed else build
        changed = bump(tag, [WORKER_FILE])
        main = _commit(MAIN_SUBJECT.format(tag=tag), changed, build) if changed else tagged
    except (PinError, OSError, subprocess.CalledProcessError) as exc:
        print(
            f"::warning::could not pin the install files before tagging {tag} ({exc}); the tag goes on the build commit"
        )
        _git("reset", "-q", "--hard", build)
        tagged = main = build
    else:
        _git("checkout", "-q", "--detach", tagged)
    return {"build": build, "tag": tagged, "main": main}


def main(argv: list[str]) -> int:
    if len(argv) >= 3 and argv[1] == "bump":
        try:
            changed = bump(argv[2], argv[3:])
        except PinError as exc:
            print(f"::error::{exc}")
            return 1
        print(f"moved to {series(argv[2])}: {', '.join(changed) or 'nothing, already there'}")
        return 0
    if len(argv) == 3 and argv[1] == "tag-commit":
        lines = "".join(f"{key}={value}\n" for key, value in tag_commit(argv[2]).items())
        if out := os.environ.get("GITHUB_OUTPUT"):
            with open(out, "a", encoding="utf-8") as fh:
                fh.write(lines)
        print(lines, end="")
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
