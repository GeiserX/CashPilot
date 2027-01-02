#!/usr/bin/env python3
"""Check a prebuilt native GUI in a disposable macOS bundle and ZIP."""

import argparse
import filecmp
import json
import os
import platform
import plistlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

WORKSPACE = Path(__file__).resolve().parents[3]
DESKTOP = WORKSPACE / "apps/desktop"
PLATFORMS = {"arm64": "darwin-arm64", "x86_64": "darwin-amd64"}
STEM = "cashpilot-desktop"
PRODUCT = "CashPilot Club Desktop"
EXECUTABLE = "CashPilot Desktop"
IDENTIFIER = "com.wails.cashpilot-desktop"
LOCALES = [
    "en",
    "es",
    "pt-BR",
    "fr",
    "de",
    "it",
    "nl",
    "pl",
    "ru",
    "uk",
    "tr",
    "ar",
    "hi",
    "id",
    "vi",
    "th",
    "fil",
    "zh-Hans",
    "ja",
    "ko",
]


def require(condition, message):
    if not condition:
        raise SystemExit(message)


def run_path(*command):
    return subprocess.check_output(command, text=True).strip()


def run(tool, *args):
    return run_path("/usr/bin/" + tool, *args)


def check_binary(binary, arch):
    actual = run("lipo", "-archs", binary)
    require(actual == arch, f"Expected only {arch}, found {actual}")
    require("EXECUTE" in run("otool", "-hv", binary), "Expected a Mach-O executable")
    # The default headless Cargo target has the same filename.
    require("/WebKit.framework/" in run("otool", "-L", binary), "Missing WebKit GUI linkage")
    build = run("xcrun", "vtool", "-show-build", binary)
    if "LC_BUILD_VERSION" in build:
        require(re.search(r"(?m)^\s*platform\s+MACOS\s*$", build), "Expected macOS")
        # A later "version" line can describe the linker.
        field = "minos"
    else:
        require("LC_VERSION_MIN_MACOSX" in build, "Missing macOS deployment target")
        field = "version"
    minimum = re.findall(rf"(?m)^\s*{field}\s+(\S+)", build)
    require(
        len(minimum) == 1 and minimum[0] in ("12", "12.0", "12.0.0"),
        f"Expected macOS 12.0, got {minimum}",
    )


def metadata():
    config = json.loads((DESKTOP / "tauri.conf.json").read_text())
    mac = json.loads((DESKTOP / "tauri.macos.conf.json").read_text())
    require(config["identifier"] == IDENTIFIER, "Unexpected bundle ID")
    require(config["mainBinaryName"] == EXECUTABLE, "Unexpected executable name")
    require(mac["productName"] == STEM, "Unexpected bundle filename")
    require(
        config["productName"] == mac["bundle"]["macOS"]["bundleName"] == PRODUCT,
        "Unexpected product name",
    )
    require(
        config["bundle"]["macOS"]["minimumSystemVersion"] == "12.0",
        "Unexpected Tauri deployment target",
    )
    require(
        mac["bundle"]["resources"]["InfoPlist.strings"] == "en.lproj/InfoPlist.strings",
        "Unexpected localized resource path",
    )

    info = plistlib.loads((DESKTOP / "Info.plist").read_bytes())
    require(info["LSHasLocalizedDisplayName"] is True, "Localized name disabled")
    require(info["CFBundleDevelopmentRegion"] == "en", "Expected English fallback")
    require(info["CFBundleLocalizations"] == LOCALES, "Unexpected localization list")
    manifest = tomllib.loads((WORKSPACE / "Cargo.toml").read_text())
    version = manifest["workspace"]["package"]["version"]
    info.update(
        CFBundlePackageType="APPL",
        CFBundleIdentifier=IDENTIFIER,
        CFBundleExecutable=EXECUTABLE,
        CFBundleDisplayName=STEM,
        CFBundleName=PRODUCT,
        CFBundleShortVersionString=version,
        CFBundleVersion=version,
        CFBundleIconFile="iconfile",
        LSMinimumSystemVersion="12.0.0",
        NSHighResolutionCapable=True,
    )
    return info


def make_icon(root, icon):
    iconset = root / "icon.iconset"
    iconset.mkdir()
    for size in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            pixels = str(size * scale)
            output = iconset / f"icon_{size}x{size}{suffix}.png"
            run(
                "sips",
                "-z",
                pixels,
                pixels,
                DESKTOP / "icons/icon.png",
                "--out",
                output,
            )
    run("iconutil", "-c", "icns", "-o", icon, iconset)
    with icon.open("rb") as stream:
        require(stream.read(4) == b"icns", "Expected an ICNS icon")


def validate(root, source, arch):
    info = metadata()
    app = root / f"{STEM}.app"
    contents = app / "Contents"
    binary = contents / "MacOS" / EXECUTABLE
    binary.parent.mkdir(parents=True)
    shutil.copyfile(source, binary)
    binary.chmod(0o755)
    check_binary(binary, arch)

    plist = contents / "Info.plist"
    plist.write_bytes(plistlib.dumps(info))
    run("plutil", "-lint", plist)
    resources = contents / "Resources"
    resources.mkdir()
    icon = resources / "iconfile.icns"
    make_icon(root, icon)
    strings = DESKTOP / "InfoPlist.strings"
    names = json.loads(run("plutil", "-convert", "json", "-o", "-", strings))
    require(
        names["CFBundleName"] == names["CFBundleDisplayName"] == PRODUCT,
        "Unexpected localized name",
    )

    files = {binary: source, plist: plist, icon: icon}
    for locale in ["Base", *LOCALES]:
        target = resources / f"{locale}.lproj/InfoPlist.strings"
        target.parent.mkdir()
        shutil.copyfile(strings, target)
        files[target] = strings

    archive = root / f"CashPilot-Desktop-{PLATFORMS[arch]}.zip"
    run("ditto", "-c", "-k", "--norsrc", "--keepParent", app, archive)
    check_archive(archive, files, binary)
    check_shown_name(root / "restored" / app.name)
    return archive


def check_shown_name(app):
    """The name Finder shows, which macOS reads from the bundle once it is registered."""
    services = "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework"
    run_path(f"{services}/Support/lsregister", "-f", app)
    script = "function run([path]) { return $.NSFileManager.defaultManager.displayNameAtPath(path).js }"
    shown = run("osascript", "-l", "JavaScript", "-e", f"ObjC.import('Foundation'); {script}", app)
    require(shown.removesuffix(".app") == PRODUCT, f"macOS shows the name {shown!r}, expected {PRODUCT!r}")


def check_archive(archive, files, binary):
    root = archive.parent
    restored = root / "restored"
    run("ditto", "-x", "-k", archive, restored)
    members = {path.relative_to(root) for path in files}
    expected = members | {parent for path in members for parent in path.parents}
    expected.discard(Path("."))
    paths = list(restored.rglob("*"))
    require(not any(path.is_symlink() for path in paths), "Unexpected ZIP symlink")
    require(
        {path.relative_to(restored) for path in paths} == expected,
        "Unexpected ZIP layout",
    )
    for path, original in files.items():
        copy = restored / path.relative_to(root)
        require(
            copy.is_file() and filecmp.cmp(original, copy, shallow=False),
            f"Changed {copy}",
        )
    require(
        os.access(restored / binary.relative_to(root), os.X_OK),
        "ZIP lost executable mode",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--arch", choices=PLATFORMS, default=platform.machine())
    parser.add_argument("--out", type=Path, help="existing folder that gets the checked ZIP")
    args = parser.parse_args()
    out = args.out and args.out.resolve(strict=True)
    require(sys.platform == "darwin" and os.getenv("CI") == "true", "macOS CI only")
    require(
        args.arch == platform.machine() and args.arch in PLATFORMS,
        "Use a native runner",
    )
    temp = Path(os.getenv("RUNNER_TEMP", ""))
    require(
        temp.is_absolute() and temp.is_dir(),
        "Expected an absolute RUNNER_TEMP directory",
    )
    source = args.binary
    require(
        not source.is_symlink() and source.is_file() and os.access(source, os.X_OK),
        "Expected a regular executable file",
    )

    for sig in (signal.SIGHUP, signal.SIGTERM):
        signal.signal(sig, lambda signum, frame: sys.exit(128 + signum))
    with tempfile.TemporaryDirectory(prefix="cashpilot-macos-", dir=temp) as scratch:
        os.environ.update(HOME=scratch, TMPDIR=scratch)
        archive = validate(Path(scratch), source, args.arch)
        if out:
            shutil.copyfile(archive, out / archive.name)
    print(f"Validated and {'kept' if out else 'removed'} unsigned {archive.name} ({args.arch}, macOS 12.0)")


if __name__ == "__main__":
    main()
