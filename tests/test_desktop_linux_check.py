"""The Linux package check refuses a file that Debian 12 or a Raspberry Pi 5 cannot start.

The listings are lines of `readelf -VW` and `readelf -lW`.
"""

from __future__ import annotations

import importlib.util
import re
from pathlib import Path

import pytest

LINUX = Path(__file__).resolve().parents[1] / "rust/packaging/desktop/linux"
spec = importlib.util.spec_from_file_location("desktop_linux_check", LINUX / "check.py")
check = importlib.util.module_from_spec(spec)
spec.loader.exec_module(check)


def _versions(*names):
    return "\n".join(
        [
            "Version needs section '.gnu.version_r' contains 6 entries:",
            "  000000: Version: 1  File: libgcc_s.so.1  Cnt: 1",
            "  0x0010:   Name: GCC_3.0  Flags: none  Version: 9",
            *(f"  0x{number:04x}:   Name: {name}  Flags: none  Version: 4" for number, name in enumerate(names)),
        ]
    )


def _segments(*alignments):
    return "\n".join(
        [
            "  Type           Offset   VirtAddr           PhysAddr           FileSiz  MemSiz   Flg Align",
            "  PHDR           0x000040 0x0000000000000040 0x0000000000000040 0x0002d8 0x0002d8 R   0x8",
            *(
                f"  LOAD           0x000000 0x0000000000000000 0x0000000000000000 0x2ab0c8 0x2ab0c8 R E {alignment}"
                for alignment in alignments
            ),
        ]
    )


def test_the_newest_version_is_found_by_number():
    listing = _versions("GLIBC_2.4", "GLIBC_2.35", "GLIBC_2.9", "GLIBC_2.2.5", "GLIBCXX_3.4.30", "GLIBCXX_3.4.9")
    assert check.newest_versions(listing) == "GLIBC 2.35, GLIBCXX 3.4.30"
    assert check.newest_versions(_versions("GLIBC_2.36")) == "GLIBC 2.36"


@pytest.mark.parametrize("name", ["GLIBC_2.37", "GLIBC_2.39", "GLIBC_3.0", "GLIBC_2.36.1", "GLIBCXX_3.4.31"])
def test_a_library_newer_than_debian_12_is_refused(name):
    with pytest.raises(ValueError, match=f"needs {re.escape(name)}, but Debian 12 has"):
        check.newest_versions(_versions("GLIBC_2.34", name))


@pytest.mark.parametrize("listing", ["", _versions(), _versions("GLIBC_2.34", "GLIBC_PRIVATE")])
def test_a_listing_that_cannot_be_judged_is_refused(listing):
    with pytest.raises(ValueError, match="no glibc version|unknown library version"):
        check.newest_versions(listing)


def test_an_arm_file_must_load_with_16_kb_pages():
    _, _, page = check.MACHINES["aarch64"]
    assert check.smallest_alignment(_segments("0x10000", "0x4000"), page) == 0x4000
    for listing in (_segments("0x10000", "0x1000"), _segments("0x2000"), _segments("0x6000"), _segments()):
        with pytest.raises(ValueError, match="a memory page can be 0x4000|no loaded segment"):
            check.smallest_alignment(listing, page)


def test_the_start_test_installs_exactly_the_packages_a_user_is_told_to_install():
    command = re.search(r"^sudo apt install (.+)$", (LINUX / "README.md").read_text(), re.M).group(1)
    script = (LINUX / "debian.sh").read_text()
    installed = re.findall(r"^apt-get install -y -qq --no-install-recommends (.+) > /dev/null$", script, re.M)
    assert installed[0] == command
    # Everything after the first install is the display and the tools that look at the window.
    assert installed[1:] == ["xvfb xauth dbus-x11 xdotool ffmpeg tesseract-ocr"]
    desktop = (LINUX.parents[2] / "apps/desktop/README.md").read_text()
    assert f"sudo apt install {command}\n" in desktop
