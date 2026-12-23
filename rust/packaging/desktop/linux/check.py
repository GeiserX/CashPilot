#!/usr/bin/env python3
"""Assemble and verify the Linux x64 desktop archive in CI."""

import argparse
import hashlib
import json
import os
import platform
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

ARCHIVE = "CashPilot-Desktop-linux-amd64.tar.gz"
MEMBER = "CashPilot Desktop"
CONFIG = Path(__file__).resolve().parents[3] / "apps/desktop/tauri.conf.json"


def assemble(gui, archive):
    # Never derive an archive path or permissions from the supplied filename.
    if gui.absolute() != gui.resolve(strict=True) or not gui.is_file():
        raise ValueError("supply a regular file without symlinks or '..'")
    with gui.open("rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or not info.st_mode & stat.S_IXUSR:
            raise ValueError("expected an owner-executable regular file")
        header = source.read(64)
        # ELF64, little endian, ET_EXEC or PIE (ET_DYN), EM_X86_64.
        if (
            len(header) != 64
            or header[:7] != b"\x7fELF\x02\x01\x01"
            or header[16:18] not in (b"\x02\x00", b"\x03\x00")
            or header[18:20] != b"\x3e\x00"
            or not any(header[24:32])  # Reject shared libraries with no entry point.
        ):
            raise ValueError("expected an x86-64 ELF executable")
        source.seek(0)
        digest = hashlib.file_digest(source, "sha256").digest()
        source.seek(0)
        member = tarfile.TarInfo(MEMBER)
        member.size = info.st_size
        member.mode = 0o755
        with tarfile.open(archive, "x:gz", format=tarfile.USTAR_FORMAT) as bundle:
            bundle.addfile(member, source)
        return info.st_size, digest


def verify(archive, size, digest):
    if archive.name != ARCHIVE:
        raise ValueError("unexpected archive name")
    restored = archive.parent / MEMBER
    with tarfile.open(archive, "r:gz") as bundle:
        entries = bundle.getmembers()
        if len(entries) != 1:
            raise ValueError("expected exactly one archive entry")
        entry = entries[0]
        if (
            entry.name != MEMBER
            or entry.type != tarfile.REGTYPE
            or entry.linkname
            or entry.mode != 0o755
            or entry.size != size
        ):
            raise ValueError("unexpected archive path, type, mode or size")
        # Copy to a fixed, new file. Never extract paths supplied by a tar header.
        with bundle.extractfile(entry) as payload, restored.open("xb") as output:
            shutil.copyfileobj(payload, output)
    with restored.open("rb") as copy:
        if hashlib.file_digest(copy, "sha256").digest() != digest:
            raise ValueError("archived bytes differ from the supplied GUI")
    restored.chmod(0o755)
    if stat.S_IMODE(restored.stat().st_mode) != 0o755:
        raise ValueError("could not restore executable permissions")
    return restored


def check_gui(binary, smoke):
    root = str(binary.parent)
    env = {
        "PATH": "/usr/bin:/bin",
        "LC_ALL": "C",
        "HOME": root,
        "TMPDIR": root,
        "XDG_RUNTIME_DIR": root,
        "XDG_CONFIG_HOME": root,
        "XDG_DATA_HOME": root,
        "XDG_CACHE_HOME": root,
        "XDG_STATE_HOME": root,
    }
    # The default Cargo stub accepts the same launch flags as the GUI.
    dynamic = subprocess.run(
        ["readelf", "-dW", binary],
        cwd=root,
        env=env,
        check=True,
        capture_output=True,
        timeout=15,
    )
    if not any(b"(NEEDED)" in line and b"[libwebkit2gtk-4.1.so." in line for line in dynamic.stdout.splitlines()):
        raise ValueError("expected the Tauri GUI with a WebKitGTK 4.1 dependency")
    if smoke:
        result = subprocess.run(
            [binary, "--resume-setup=bad"],
            cwd=root,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=10,
        )
        expected = b"CashPilotClub Desktop: --resume-setup is unsupported in this build\n"
        if result.returncode != 2 or result.stdout or result.stderr != expected:
            raise ValueError("unexpected headless launch result")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gui", type=Path, help="trusted prebuilt Linux x64 GUI")
    parser.add_argument("--smoke", action="store_true", help="execute the restored CLI guard")
    parser.add_argument("--out", type=Path, help="existing folder that gets the checked archive")
    args = parser.parse_args()
    if sys.platform != "linux" or platform.machine() != "x86_64":
        parser.error("run on Linux x86_64")
    config = json.loads(CONFIG.read_text(encoding="utf-8"))
    if config.get("mainBinaryName") != MEMBER:
        raise ValueError("Tauri mainBinaryName differs from the legacy archive member")
    with tempfile.TemporaryDirectory(prefix="cashpilot-linux-", dir="/tmp") as root:
        archive = Path(root) / ARCHIVE
        size, digest = assemble(args.gui, archive)
        restored = verify(archive, size, digest)
        check_gui(restored, args.smoke)
        if args.out:
            shutil.copyfile(archive, args.out.resolve(strict=True) / ARCHIVE)
    print(f"Verified and {'kept' if args.out else 'discarded'} {ARCHIVE} ({MEMBER}, 0755, {size} bytes)")
    if args.smoke:
        print("Headless launch guard passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, EOFError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        sys.exit(f"Linux desktop archive check failed: {error}")
