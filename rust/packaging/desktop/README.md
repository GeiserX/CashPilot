# Desktop package checks

These checks run against uninstalled GUI builds of the desktop
application. Each platform stages the existing distribution names in temporary
storage. No native executable, archive or installer is published.

| Platform | Coverage |
| --- | --- |
| [Linux x64 and Arm64](linux/README.md) | Verify a one-file tarball, restore its permissions, invoke the malformed flag guard and refuse a file that Debian 12 cannot start. |
| [Windows x64 and Arm64](windows/README.md) | Inspect the portable executable, its GUI subsystem, version resource and application manifest. |
| [macOS](macos/README.md) | Check one native architecture, the macOS 12 minimum, bundle identity, localized names and ZIP contents. |

The [desktop workflow](../../../.github/workflows/rust-desktop.yml) builds
the screens once and the application for Linux, Windows and macOS, on
x64 and Arm64 for Linux and Windows. Only the built screens are retained
as an intermediate job artifact, for one day. The Linux files are checked
and opened on Ubuntu 22.04, where the release files are built. The window
check runs on `ubuntu-latest`. It launches the original GUI from the same
build in a temporary display. It checks the Dashboard and its style, copies
the Fleet API key and changes the language. It passes a resume request to the
running instance, then opens fresh instances with and without that request,
which must have the new language. At the end it opens a window on the settings of
an earlier version, with background earning set up for another copy of this
version. The start must keep a copy of those settings, and the page must open
with the note about the other copy. The outer timeout bounds the whole session.

The [workspace workflow](../../../.github/workflows/rust.yml) checks the
native macOS bundle on the standard hosted runner. An architecture missing
from the runner pool still needs its own validation before cutover.

The Windows job also builds the [per-user setup](windows/README.md#rust-installer)
and runs its install and uninstall check.

## Files for users

The [desktop build](../../../.github/workflows/desktop-build.yml) makes the
files a user downloads, in the release profile. Start it by hand, or push a
commit to a `desktop-trial/<name>` branch. It has read permission only, holds
no credentials and publishes nothing. Its files are unsigned and stay one day
as artifacts of the run. Their version is `0.0.<run number>`.

| Step | What must pass |
| --- | --- |
| `cashpilot-env` | [start_program.sh](linux/start_program.sh): static for amd64 and arm64, and it starts in an empty root folder. |
| Each system and processor | Release build and Desktop tests, then the package checks above with `--out`, which keeps the checked archive. |
| Open | [open.sh](open.sh) and [open.ps1](windows/open.ps1): the packed application lives for 20 seconds with its own window. Then the page in it is read: a heading, a text that needs an answer of Rust, and the colour of the style sheet ([macOS](macos/page.sh), [Linux](linux/page.sh), [Windows](windows/page.ps1)). |
| Windows setup | [nsis.ps1](windows/nsis.ps1) installs one fixed NSIS version, then the setup is built and checked. Each setup accepts only its own processor. |
| Debian 12 and 13 | [debian.sh](linux/debian.sh): each Linux file opens with only the packages a user is told to install. |
| All files | Exactly the eight Desktop files, one `SHA256SUMS`, and a dry run of the package manifests. |

[version.sh](version.sh) sets the version. `tests/test_desktop_build.py` lists
what the workflow may contain, so a new action or permission needs a change there.

No check here exercises service installation. Keep installed clients in place
while that upgrade path remains open.

## Signed files

The [release files workflow](../../../.github/workflows/desktop-release.yml) makes
the files of one version. Start it by hand on `main` with a tag such as `v4.0.0`.
It runs the desktop build above, then [sign.sh](macos/sign.sh) signs, notarizes and
staples both macOS applications, and each signed one must open again. Its artifacts
stay one day: `desktop-release-files` holds the eight files, and
`desktop-homebrew-cask` the filled cask. It publishes nothing.

The Apple secrets are in the `desktop-release` environment, which admits only
`main`. Do not copy them to the repository's secrets, where a workflow of any
branch could read them. The Windows files are not signed.

## Package manifests

[manifests/](manifests/) holds the Homebrew cask, the AUR `PKGBUILD` and the
winget manifests as templates for the CashPilotClub release. After a release is
published, fill them with

```sh
packaging/desktop/manifests/render.sh vX.Y.Z [OUT]
```

It downloads the Desktop assets, checks each against the release's
`SHA256SUMS` and the names inside the archives, and writes the filled copies
to `OUT`. The templates are never rewritten, so no stale version or all-zero
checksum is committed. Copy the filled files to the tap, the AUR and
winget-pkgs.

An earlier version that does something this one cannot do yet must stay (`--check --upgrade`
answers that). The Windows setup asks before it replaces anything, and winget runs that setup.
The answer 0 comes with a text for the user when an earlier version has data here: what this version
does not have yet. The setup shows it with OK and Cancel, Homebrew prints it before the install.
A package of the AUR cannot refuse in time, so no 4.0.0 goes there: wait for 4.0.1.
