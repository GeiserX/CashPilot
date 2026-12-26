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
| All files | Exactly the eight Desktop files, their `CashPilot-Desktop-SHA256SUMS`, and a dry run of the package manifests. |

[version.sh](version.sh) sets the version. `tests/test_desktop_build.py` lists
what the workflow may contain, so a new action or permission needs a change there.

No check here exercises service installation. Keep installed clients in place
while that upgrade path remains open.

## Signed files

The [release files workflow](../../../.github/workflows/desktop-release.yml) makes
the files of one version. Start it by hand on `main` with a tag such as `v4.0.0`.
It runs the desktop build above, then [sign.sh](macos/sign.sh) signs, notarizes and
staples both macOS applications, and each signed one must open again. It changes no
release. The artifact `desktop-release-files-vX.Y.Z` holds the files a release gets, and
stays 30 days.

All Desktop files of a version match one build, and nothing public is ever replaced. Two
builds of a version can exist, for example when a run broke off after it had signed. Files
that differ between them never stand together: publishing stops at the first public file
with other bytes and changes nothing.

To avoid an accidental second build, a run stops when a finished run has the files, and names
that run. The option `sign_again` builds all the same, but never for a release that has a
Desktop file. When a run made the files but did not finish, choose "Re-run failed jobs", or
start a new build.

## Publish

First look at the server's release run of the same version. Start here only when all of it
is green, including its last push to `main`. A server run that has to be repeated stops while
a release has only some of the Desktop files.

Start the same workflow again with the tag, `publish` and the number of the run that
made the files. It builds and signs nothing. First it requires that the release is
public and the newest one, that the server's files on it are intact, that the tag is still
the commit which the server's release made, that the run was built from the files of the
tag, and that the `release_gate` test is green. Then
[desktop-publish.sh](../../../.github/scripts/desktop-publish.sh) adds ten files:

| File | What it is |
| --- | --- |
| `CashPilot-Desktop-darwin-{amd64,arm64}.zip` | The signed macOS applications |
| `CashPilot-Desktop-linux-{amd64,arm64}.tar.gz` | The Linux programs |
| `CashPilot-Desktop-windows-{amd64,arm64}-setup.exe` | The Windows setup for one user, not signed |
| `CashPilot-Desktop-windows-{amd64,arm64}.exe` | The portable Windows program, not signed |
| `CashPilot-Desktop-provenance.intoto.jsonl` | The build provenance of the eight files and their checksums |
| `CashPilot-Desktop-SHA256SUMS` | The checksums of the eight files. It goes up last: a release that has it is complete. |

The `SHA256SUMS` of the server and its other files are never changed. The script only
adds: it skips a file that is there with the same bytes, and stops at one with other
bytes. After a failure, start the same publication again.

GitHub keeps the files of a run for 30 days. That is only how long they are kept. When
somebody starts the run again and it makes the files once more, a new publication takes the
files of the newest attempt that succeeded, and they can be other files than the ones you
tested. If no build with the same bytes is left before the release is complete, make a new
version.

Only one run of this workflow works at a time, and one more can wait. A third start cancels
the one that waits, and only the list of runs shows it. So look at that list after you
start one, and start yours again if it was cancelled. Before each upload, the script reads the list
of files again. GitHub has no way to read and write in one step, so somebody else can still
change a file in the moment between them. The check after the upload finds that and stops,
but the checksums can be public by then.

An upload that breaks off can leave an unfinished entry that holds the name. The script
deletes nothing: it stops and prints the entry and what to do, step by step. Only an entry
with size 0 and state `starter` may be removed, and only after you have looked again and it
still has the same ID, name, size and state.

At the end the workflow downloads all 14 files of the release, ten of Desktop and four of the
server, and checks them. From these checked files it makes the Homebrew cask, as the artifact
`desktop-homebrew-cask`.

The Apple secrets are in the `desktop-release` environment, which admits only
`main`. Do not copy them to the repository's secrets, where a workflow of any
branch could read them.

### The Windows files are not signed

They have no publisher signature, as in version 2.3.0. This is what a user sees:

- A browser can warn about the download, because few people have downloaded the file yet.
- At the first start, Windows shows "Windows protected your PC". "More info" and then
  "Run anyway" starts the program. Each new version begins again without a reputation, so
  the warning comes back.
- Where Smart App Control is on, Windows 11 can block the file, and there is no button to
  continue. The rules of a company can block it in the same way. This version has no way around that.

So a user has to check the file before the first start. The checksum shows that the download
is the file on the release page. In PowerShell:

```powershell
(Get-FileHash .\CashPilot-Desktop-windows-amd64-setup.exe -Algorithm SHA256).Hash
```

The result must be the value for this file in `CashPilot-Desktop-SHA256SUMS`. Capital and small
letters do not matter. The provenance shows that this repository built it. With the GitHub CLI:

```powershell
gh attestation verify .\CashPilot-Desktop-windows-amd64-setup.exe -R GeiserX/CashPilot
```

## Package manifests

Only Homebrew gets this release, as the cask `cashpilotclub`. Nothing goes to the AUR
or to winget. [manifests/](manifests/) also holds templates for those two, and only the
desktop build fills them, as a dry run.

Copy the cask from the artifact `desktop-homebrew-cask` of the publishing run to the tap.
The command below makes the same cask again. Use it only when that run is green, because it
checks less: the two macOS files against the checksums, but not the provenance and not the
other files. If the run is not green, start the publication again.

```sh
packaging/desktop/manifests/render.sh vX.Y.Z [OUT]
```

It downloads both macOS files, checks each against `CashPilot-Desktop-SHA256SUMS`
and the name inside, and writes the filled cask to `OUT`. The templates are never
rewritten, so no stale version or all-zero checksum is committed.

An earlier version that does something this one cannot do yet must stay (`--check --upgrade`
answers that). The Windows setup asks before it replaces anything, and winget runs that setup.
The answer 0 comes with a text for the user when an earlier version has data here: what this version
does not have yet. The setup shows it with OK and Cancel, Homebrew prints it before the install.
A package of the AUR cannot refuse in time, so no 4.0.0 goes there: wait for 4.0.1.
