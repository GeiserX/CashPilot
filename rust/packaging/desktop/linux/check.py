#!/usr/bin/env python3
"""Assemble and verify the Linux desktop archive of this machine's processor in CI."""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

# Per processor: the name in the archive, ELF's machine number and the largest memory page.
# A Raspberry Pi 5 runs its default kernel with 16 KB pages.
MACHINES = {"x86_64": ("amd64", b"\x3e\x00", 0x1000), "aarch64": ("arm64", b"\xb7\x00", 0x4000)}
# The oldest system the files must start on is Debian 12, with glibc 2.36 and GCC 12's libstdc++.
# A weak need counts too: the loader accepts it, but it shows that the build system is too new.
NEWEST = {"GLIBC": (2, 36), "GLIBCXX": (3, 4, 30)}
MEMBER = "CashPilot Desktop"
CONFIG = Path(__file__).resolve().parents[3] / "apps/desktop/tauri.conf.json"


def newest_versions(listing):
    """The newest glibc and libstdc++ version in `readelf -VW` output; refuse one that is too new."""
    found = {}
    for library, name in re.findall(r"\bName: (GLIBC|GLIBCXX)_(\S+)", listing):
        if not re.fullmatch(r"[0-9]+(\.[0-9]+)*", name):
            raise ValueError(f"unknown library version {library}_{name}")
        version = tuple(map(int, name.split(".")))
        if version > NEWEST[library]:
            limit = ".".join(map(str, NEWEST[library]))
            raise ValueError(f"needs {library}_{name}, but Debian 12 has {library}_{limit}")
        found[library] = max(version, found.get(library, ()))
    if "GLIBC" not in found:
        raise ValueError("found no glibc version")
    return ", ".join(f"{library} {'.'.join(map(str, version))}" for library, version in sorted(found.items()))


def smallest_alignment(listing, page):
    """The smallest alignment of a loaded segment in `readelf -lW` output; refuse one below a page."""
    found = [int(line.split()[-1], 16) for line in listing.splitlines() if line.split()[:1] == ["LOAD"]]
    if not found:
        raise ValueError("found no loaded segment")
    if any(alignment % page for alignment in found):
        raise ValueError(f"a segment is aligned to {min(found):#x}, but a memory page can be {page:#x}")
    return min(found)


def sha256(source):
    digest = hashlib.sha256()
    while block := source.read(1 << 20):
        digest.update(block)
    return digest.digest()


def assemble(gui, archive, machine):
    # Never derive an archive path or permissions from the supplied filename.
    if gui.absolute() != gui.resolve(strict=True) or not gui.is_file():
        raise ValueError("supply a regular file without symlinks or '..'")
    with gui.open("rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or not info.st_mode & stat.S_IXUSR:
            raise ValueError("expected an owner-executable regular file")
        header = source.read(64)
        # ELF64, little endian, ET_EXEC or PIE (ET_DYN), this machine's processor.
        if (
            len(header) != 64
            or header[:7] != b"\x7fELF\x02\x01\x01"
            or header[16:18] not in (b"\x02\x00", b"\x03\x00")
            or header[18:20] != machine
            or not any(header[24:32])  # Reject shared libraries with no entry point.
        ):
            raise ValueError("expected an ELF executable for this machine's processor")
        source.seek(0)
        digest = sha256(source)
        source.seek(0)
        member = tarfile.TarInfo(MEMBER)
        member.size = info.st_size
        member.mode = 0o755
        with tarfile.open(archive, "x:gz", format=tarfile.USTAR_FORMAT) as bundle:
            bundle.addfile(member, source)
        return info.st_size, digest


def verify(archive, size, digest):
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
        if sha256(copy) != digest:
            raise ValueError("archived bytes differ from the supplied GUI")
    restored.chmod(0o755)
    if stat.S_IMODE(restored.stat().st_mode) != 0o755:
        raise ValueError("could not restore executable permissions")
    return restored


def check_gui(binary, page, smoke):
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
    dynamic, versions, segments = (
        subprocess.run(
            ["readelf", option, binary], cwd=root, env=env, check=True, capture_output=True, text=True, timeout=15
        ).stdout
        for option in ("-dW", "-VW", "-lW")
    )
    if not any("(NEEDED)" in line and "[libwebkit2gtk-4.1.so." in line for line in dynamic.splitlines()):
        raise ValueError("expected the Tauri GUI with a WebKitGTK 4.1 dependency")
    print(f"Needs {newest_versions(versions)}; segments aligned to {smallest_alignment(segments, page):#x}")
    if smoke:
        result = subprocess.run(
            [binary, "--resume-setup=bad"],
            cwd=root,
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=10,
        )
        expected = b"CashPilot Club Desktop: --resume-setup is unsupported in this build\n"
        if result.returncode != 2 or result.stdout or result.stderr != expected:
            raise ValueError("unexpected headless launch result")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gui", type=Path, help="trusted prebuilt Linux GUI")
    parser.add_argument("--smoke", action="store_true", help="execute the restored CLI guard")
    parser.add_argument("--out", type=Path, help="existing folder that gets the checked archive")
    args = parser.parse_args()
    if sys.platform != "linux" or platform.machine() not in MACHINES:
        parser.error(f"run on Linux {' or '.join(MACHINES)}")
    name, machine, page = MACHINES[platform.machine()]
    name = f"CashPilot-Desktop-linux-{name}.tar.gz"
    config = json.loads(CONFIG.read_text(encoding="utf-8"))
    if config.get("mainBinaryName") != MEMBER:
        raise ValueError("Tauri mainBinaryName differs from the legacy archive member")
    with tempfile.TemporaryDirectory(prefix="cashpilot-linux-", dir="/tmp") as root:
        archive = Path(root) / name
        size, digest = assemble(args.gui, archive, machine)
        restored = verify(archive, size, digest)
        check_gui(restored, page, args.smoke)
        if args.out:
            shutil.copyfile(archive, args.out.resolve(strict=True) / name)
    print(f"Verified and {'kept' if args.out else 'discarded'} {name} ({MEMBER}, 0755, {size} bytes)")
    if args.smoke:
        print("Headless launch guard passed")


if __name__ == "__main__":
    try:
        main()
    except (OSError, EOFError, ValueError, tarfile.TarError, subprocess.SubprocessError) as error:
        sys.exit(f"Linux desktop archive check failed: {error}")
