#!/bin/sh
set -eu

# Ensure newly created files (DB, Fernet key, backups) are owner-only (0600/0700)
umask 077

# P1-3: capture and validate numeric UID; a failed `id -u` must never leave the
# process running as root.
uid=$(id -u) || {
  echo "entrypoint: id -u failed" >&2
  exit 1
}
case "$uid" in
  ''|*[!0-9]*)
    echo "entrypoint: invalid uid '$uid'" >&2
    exit 1
    ;;
esac
if [ "$uid" != "0" ]; then
  exec "$@"
fi

# P1-1 / P1-2: descriptor-relative ownership repair using python3 (openat +
# O_NOFOLLOW + fstat + fchown/fchmod on the opened fd). Never follows symlinks,
# never crosses mounts, checks link count on the opened fd, chowns the top
# folder only when owned by root, chmods only after a successful chown, skips
# recursive repair when /proc/self/mountinfo cannot be read, and reports errors.
_run_fd_repair() {
  target="$1"
  recursive="$2"
  chmod_root="$3"
  "${CP_PYTHON_BIN:-python3}" -I - "$target" "$recursive" "$chmod_root" "${CP_MOUNTINFO_PATH:-/proc/self/mountinfo}" "${CP_REPAIR_FROM_UID:-0}" <<'PYEOF'
import errno
import os
import pwd
import re
import stat
import sys

target, rec_flag, chmod_flag, mountinfo_path, from_uid_str = sys.argv[1:6]
recursive = rec_flag == "1"
chmod_root = int(chmod_flag, 8) if chmod_flag else None
from_uid = int(from_uid_str)

try:
    to_uid = pwd.getpwnam("cashpilot").pw_uid
except KeyError:
    to_uid = 1000
to_gid = 0


def unescape_mountinfo(raw: bytes) -> bytes:
    return re.sub(rb"\\([0-7]{3})", lambda m: bytes([int(m.group(1), 8) & 0xFF]), raw)


# Mount points stay raw bytes and records split only on LF, so a name with
# U+2028 or undecodable bytes still matches the directory entry it names.
def parse_submounts(text: bytes, root: str) -> set[bytes]:
    prefix = os.fsencode(root).rstrip(b"/") + b"/"
    mounts: set[bytes] = set()
    for line in text.split(b"\n"):
        parts = line.split(b" ")
        if len(parts) > 4:
            mp = unescape_mountinfo(parts[4])
            if mp.startswith(prefix):
                mounts.add(mp.rstrip(b"/"))
    return mounts


open_dir_flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0)
open_child_flags = os.O_RDONLY | os.O_NOFOLLOW | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NONBLOCK", 0)

try:
    root_fd = os.open(target, open_dir_flags)
except FileNotFoundError:
    sys.exit(0)
except OSError as exc:
    if exc.errno == errno.ELOOP or (exc.errno == errno.ENOTDIR and os.path.islink(target)):
        print(f"entrypoint: {target} is a symlink; ownership not changed", file=sys.stderr)
        sys.exit(0)
    if exc.errno == errno.ENOTDIR:
        sys.exit(0)
    print(f"entrypoint: cannot open {target}: {exc}", file=sys.stderr)
    sys.exit(0)

errors: list[str] = []
try:
    try:
        root_st = os.fstat(root_fd)
    except OSError as exc:
        print(f"entrypoint: cannot stat {target}: {exc}", file=sys.stderr)
        sys.exit(0)
    if root_st.st_uid == from_uid:
        try:
            os.fchown(root_fd, to_uid, to_gid)
        except OSError as exc:
            errors.append(f"fchown {target} failed: {exc}")
        else:
            if chmod_root is not None:
                try:
                    os.fchmod(root_fd, chmod_root)
                except OSError as exc:
                    errors.append(f"fchmod {target} failed: {exc}")
                    # Hand it back so the next start sees it root-owned and retries the mode.
                    try:
                        os.fchown(root_fd, root_st.st_uid, root_st.st_gid)
                    except OSError as exc:
                        errors.append(f"restoring the owner of {target} failed: {exc}")

    # M2 (P1-2): never recurse into a share root owned by a foreign user.
    if root_st.st_uid not in (from_uid, to_uid):
        print(f"entrypoint: skipping ownership repair of {target} (owner uid {root_st.st_uid})", file=sys.stderr)
        recursive = False

    if recursive:
        try:
            with open(mountinfo_path, "rb") as fh:
                mounts = parse_submounts(fh.read(), target)
        except OSError as exc:
            errors.append(f"cannot read {mountinfo_path} ({exc}); skipping recursive repair of {target}")
        else:
            root_dev = root_st.st_dev
            MAX_WALK_DEPTH = 256
            # M3: iterative explicit stack of [dir_fd, cur_path, depth, owned_fd, names_iter].
            stack: list[list[object]] = [[root_fd, target.rstrip("/"), 0, False, None]]
            try:
                while stack:
                    frame = stack[-1]
                    dir_fd = frame[0]
                    cur_path = frame[1]
                    depth = frame[2]
                    names_iter = frame[4]
                    if names_iter is None:
                        if depth >= MAX_WALK_DEPTH:
                            errors.append(f"max walk depth ({MAX_WALK_DEPTH}) exceeded at {cur_path}; skipping subtree")
                            _, _, _, owned_fd, _ = stack.pop()
                            if owned_fd:
                                os.close(dir_fd)
                            continue
                        try:
                            names_iter = iter(os.listdir(dir_fd))
                        except OSError as exc:
                            errors.append(f"cannot read directory {cur_path}: {exc}")
                            _, _, _, owned_fd, _ = stack.pop()
                            if owned_fd:
                                os.close(dir_fd)
                            continue
                        frame[4] = names_iter
                    try:
                        name = next(names_iter)
                    except StopIteration:
                        _, _, _, owned_fd, _ = stack.pop()
                        if owned_fd:
                            os.close(dir_fd)
                        continue
                    child_path = f"{cur_path}/{name}"
                    if os.fsencode(child_path) in mounts:
                        continue
                    try:
                        child_fd = os.open(name, open_child_flags, dir_fd=dir_fd)
                    except OSError as exc:
                        if exc.errno in (errno.ELOOP, errno.ENOENT):
                            continue
                        errors.append(f"cannot open {child_path}: {exc}")
                        continue
                    keep_open = False
                    try:
                        try:
                            st = os.fstat(child_fd)
                        except OSError as exc:
                            errors.append(f"cannot stat {child_path}: {exc}")
                            continue
                        if st.st_dev != root_dev:
                            continue
                        mode = stat.S_IFMT(st.st_mode)
                        if mode == stat.S_IFDIR:
                            if st.st_uid == from_uid:
                                try:
                                    os.fchown(child_fd, to_uid, to_gid)
                                except OSError as exc:
                                    errors.append(f"fchown {child_path} failed: {exc}")
                            stack.append([child_fd, child_path, depth + 1, True, None])
                            keep_open = True
                        elif mode == stat.S_IFREG:
                            if st.st_nlink == 1 and st.st_uid == from_uid:
                                try:
                                    os.fchown(child_fd, to_uid, to_gid)
                                except OSError as exc:
                                    errors.append(f"fchown {child_path} failed: {exc}")
                    finally:
                        if not keep_open:
                            os.close(child_fd)
            finally:
                for fd_i, _, _, owned_i, _ in stack:
                    if owned_i:
                        os.close(fd_i)
finally:
    os.close(root_fd)

for err in errors:
    print(f"entrypoint: {err}", file=sys.stderr)
if errors:
    print(f"entrypoint: ownership repair of {target} finished with {len(errors)} error(s)", file=sys.stderr)
PYEOF
}

# D1: fix ownership only on exact /data (and /fleet below); never follow symlinks.
fix_data_dir() {
  _run_fd_repair "$1" 1 0700
}

fix_fleet_dir() {
  _run_fd_repair "$1" 0 ""
}

DATA_DIR="${CASHPILOT_DATA_DIR:-/data}"
FLEET_DIR="${CASHPILOT_FLEET_DIR:-/fleet}"

if [ "$DATA_DIR" = "/data" ]; then
  fix_data_dir /data
else
  echo "entrypoint: CASHPILOT_DATA_DIR=$DATA_DIR is custom; ownership not changed" >&2
fi

if [ "$FLEET_DIR" = "/fleet" ]; then
  fix_fleet_dir /fleet
else
  echo "entrypoint: CASHPILOT_FLEET_DIR=$FLEET_DIR is custom; ownership not changed" >&2
fi

# If Docker socket exists, ensure the cashpilot user can access it.
SOCK=/var/run/docker.sock
case "${DOCKER_HOST:-}" in
  unix:///run/cashpilot-docker/*) SOCK= ;;
esac
if [ -n "$SOCK" ] && [ -S "$SOCK" ]; then
  SOCK_GID=$(stat -c '%g' "$SOCK" 2>/dev/null || stat -f '%g' "$SOCK" 2>/dev/null)
  if [ -n "$SOCK_GID" ] && [ "$SOCK_GID" != "0" ]; then
    addgroup -g "$SOCK_GID" -S docker 2>/dev/null || true
    addgroup cashpilot docker 2>/dev/null || true
  else
    addgroup cashpilot root 2>/dev/null || true
  fi
fi

exec su-exec cashpilot "$@"
