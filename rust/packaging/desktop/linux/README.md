# Linux desktop archive

## What a user needs

`CashPilot-Desktop-linux-amd64.tar.gz` is for a 64-bit Intel or AMD computer.
`CashPilot-Desktop-linux-arm64.tar.gz` is for a 64-bit Arm computer, such as a
Raspberry Pi with the 64-bit Raspberry Pi OS. The oldest system both files
support is Debian 12 (Raspberry Pi OS "Bookworm"). On Debian, Raspberry Pi OS
and Ubuntu, install these packages first:

```sh
sudo apt install ca-certificates libwebkit2gtk-4.1-0 libayatana-appindicator3-1
```

[debian.sh](debian.sh) proves it. In an empty Debian 12 and an empty Debian 13
container it installs these packages only, starts the application, then adds a
virtual display. The window must open, and the update check must be able to make
a secure connection. The desktop build runs it for both files.

## Disposable archive check

Use an isolated x86_64 or Arm64 Linux CI runner with Python 3.10+, GNU `readelf`
and a trusted, already built [desktop GUI](../../../apps/desktop/README.md).
The input must be an owner-executable regular file. Supply its direct path
without symlinks or `..`. Run from the Rust workspace.

```sh
python3 packaging/desktop/linux/check.py target/release/cashpilot-desktop
```

The check follows the Linux step of CashPilot-Desktop's
`.github/workflows/desktop-release.yml` at `26eaf87a`. It creates
`CashPilot-Desktop-linux-ARCH.tar.gz` in a fresh private directory under
`/tmp`, with `amd64` or `arm64` for the runner's processor. It reopens the archive and requires exactly one regular file at the
root, `CashPilot Desktop`, matching Tauri's `mainBinaryName`. The member
has mode `0755`. The check copies its contents to a fixed path, verifies
the size and SHA-256 against the input and checks the restored mode.
It rejects other ELF architectures and requires a direct WebKitGTK 4.1
dependency to distinguish the current GUI from the default Cargo stub.

It also reads what the file asks of the system, and prints it:

- The newest `GLIBC_` and `GLIBCXX_` version must be one Debian 12 has: 2.36
  and 3.4.30. A program built on a newer system fails this, because it does not
  start on an older one. The release files are built on Ubuntu 22.04.
- On Arm64 every loaded segment must be aligned to 16 KB at least. A Raspberry
  Pi 5 uses memory pages of that size.

### Optional headless smoke check

Use a disposable runner without credentials, with execution allowed under
`/tmp` and the GUI's runtime libraries available. The input can also be
the Tauri CLI output. For example, with a prebuilt copy at this path, run

```sh
python3 packaging/desktop/linux/check.py --smoke 'target/release/CashPilot Desktop'
```

Only `--smoke` executes the restored program. It runs with a private working
directory, home and XDG paths, a minimal environment and a ten-second timeout.
The malformed `--resume-setup=bad` flag must trigger the Rust launch guard's
specific diagnostic and exit 2 before window, tray or instance setup. This
checks the loader and argument handling. It does not exercise the webview,
embedded client, tray, IPC, updates or compatibility with installed versions.
The linkage check cannot establish build provenance. The temporary directory
does not sandbox the executable.

Both commands discard the archive and restored copy on normal exit or
handled failure. Pass `--out DIR` to keep the checked archive in an existing
folder. The script has no build, installation, signing, upload or
publication step.
