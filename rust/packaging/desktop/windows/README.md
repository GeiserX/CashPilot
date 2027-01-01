# Windows portable desktop check

There is one portable application and one setup for x64 (`amd64`) and one of
each for Arm (`arm64`). Every script takes the processor as a parameter.

Run [check.ps1](check.ps1) in a disposable GitHub-hosted Windows job of the same
processor, without secrets. Supply a trusted, already staged [GUI](../../../apps/desktop/README.md)
under `GITHUB_WORKSPACE` or `RUNNER_TEMP` with no reparse points. The example
uses the current workspace version. Supply the intended three-part version
independently of the executable, stripping the leading `v` from a release tag.

From the Rust workspace, the PowerShell 7 step is

```yaml
- name: Check Windows portable metadata
  shell: pwsh
  env:
    DESKTOP_RUNNER: ${{ runner.environment }}
  run: |
    ./packaging/desktop/windows/check.ps1 -Candidate 'dist/CashPilot-Desktop-windows-amd64.exe' -ExpectedVersion '4.0.0' -Arch amd64
```

Use `runs-on: windows-latest`, or `windows-11-arm` with `-Arch arm64`. The script checks the CI and runner variables
before inspecting files. These prevent accidental local use and depend on
the job supplying the real runner context. The check is read-only. It
leaves the supplied file in place and produces only a log message or a
terminating error. It never starts the candidate or installer, accesses
application state, installs dependencies, signs, uploads or publishes.

## What passes

- The exact portable filename, including case, and a PE32+ executable for that processor
  with a nonzero entry point, the Windows GUI subsystem and no DLL flag.
- A version resource with `CashPilotClub Desktop` for both product name and
  file description. File and product version strings must match the expected
  version with an optional fourth `.0`. Both fixed versions must match with
  a zero fourth component.
- Embedded application manifest resource type 24, ID 1. Each numeric language
  variant must have one execution level, `asInvoker` with `uiAccess="false"`.
  The check reads XML from the PE resource tree with DTDs prohibited.
  It limits the resource tree to 64 MiB and each manifest to 1 MiB.
- The [Tauri configuration](../../../apps/desktop/tauri.conf.json) must
  retain the product name, `CashPilot Desktop` binary stem, GUI feature and
  `com.wails.cashpilot-desktop` identifier. The identifier check covers
  source configuration only.

These are acceptance requirements for the portable candidate. The legacy
workflow checks elevation on the **installer**. It does not establish the
portable manifest or version fields. A pass cannot establish provenance,
embedded client behavior, WebView2 availability or successful startup.

## Per-user installer contract

The reference is CashPilot-Desktop at `26eaf87a`, specifically
`.github/workflows/desktop-release.yml`, `build/windows/installer/project.nsi`,
`uninstall.go` and `scripts/windows-installer-check.ps1`.

- The release job copies `CashPilot Desktop.exe` to the portable filename
  above. NSIS packages the same payload in `CashPilot-Desktop-setup.exe`,
  published as `CashPilot-Desktop-windows-amd64-setup.exe`. When signing is
  configured, the job signs the payload, rebuilds setup and signs setup.
- Setup runs as the current user without requesting elevation, checks the
  architecture and handles WebView2. The default destination is
  `%LOCALAPPDATA%\Programs\CashPilot Desktop`. Installed and portable copies
  share `%APPDATA%\CashPilot Desktop`. Upgrades stop only copies running
  from the installed executable path. Setup, and an uninstall that stops
  early, leave a `\CashPilot\Helper` task that starts that executable as it
  was: it runs again if it ran, and it stays off if the user switched it off.
  One case differs: the uninstall has already removed the task, and then cannot
  delete the executable (exit code 68). The task does not come back then.
- Setup replaces old `CashPilot Desktop` shortcuts with `CashPilotClub Desktop`
  shortcuts on the current user's desktop and Start menu. The 64-bit
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CashPilotDesktop`
  entry records the display name, tag version, publisher `GeiserX`, location,
  icon and quoted `uninstall.exe` command with `/S` for quiet removal.
  There is no machine-wide entry.
- Uninstall calls the installed executable with `--uninstall-cleanup` to stop
  and remove the helper and clear the `!CashPilotResumeSetup` RunOnce value.
  Default removal keeps earners and data. `/REMOVEEARNERS` (or its box) adds
  `--remove-earners --remove-all-desktop-containers`, so the containers
  Desktop made go too. `/DELETEDATA` adds `--delete-data` for settings,
  stored app secrets and data. Either option removes the folder's native
  earners and their firewall rules. Secure VM data stays.
- `/DELETEDATA` deletes nothing while CashPilotClub is open from another folder,
  such as the portable copy. The uninstaller first closes the copies that run
  from its own folder. If the data are still in use, it says that CashPilotClub
  has to be closed first, ends with exit code 67, and leaves the application, its
  shortcuts and its entry in place, so the user can uninstall again. With `/S`
  it shows no window.
- It ends the same way, before it removes anything, when the helper task starts
  another copy that uses the same data, whether that helper runs or not: Windows
  can start it at any time. Closing it does not help. The text names that copy and
  says to uninstall it first, or to uninstall this one without deleting the data.
- On any other cleanup failure the uninstaller sets exit code 2 and continues removing
  its files, both shortcut names and the user entry. It removes the install
  directory only if empty. The installed WebView2 cache always goes and the
  portable cache goes only with data deletion.

### Rust `--uninstall-cleanup`

The Rust executable accepts the same cleanup call, with these differences
from the reference.

- The helper task is one per Windows user. Cleanup removes it only when it
  is proven to serve the cleaned data folder and starts no other copy that
  exists, such as the portable one. `--remove-account-helper` removes it
  whichever folder it serves and whatever it starts.
- A task can start the executable that the uninstaller deletes and still
  serve a sibling data folder. Plain cleanup keeps that task. An installer
  that adopts this contract must keep or rebind the task, or remove it on
  purpose with `--remove-account-helper`, before it deletes the executable.
  The uninstaller removes the task when its action starts the executable it
  deletes, and keeps a task that starts another copy.
- An upgrade installs into the folder the entry's `InstallLocation` names.
- `--delete-data` removes the selected folder, with the file-backed secrets
  in it. It keeps the shared OS keychain entries, because another data folder
  of the same Windows user can use them. To remove those entries, pass
  `--delete-shared-keychain` with the first `--delete-data` request. After
  the folder is gone, the flag is refused.
- Docker earner containers carry no data-folder label, so cleanup keeps them
  and prints how to remove them. `--remove-all-desktop-containers` removes
  every CashPilot Desktop container on the Docker daemon, worker and
  unrelated containers excluded. It skips that removal while a helper of
  another data folder runs or its state cannot be read.

## Rust gaps

A plain Cargo build produces `cashpilot-desktop.exe`. The Tauri CLI uses
`CashPilot Desktop.exe`. Neither name alone satisfies the staged asset
contract. CI stages the Cargo output under the portable asset name.
The [entry point](../../../apps/desktop/src/main.rs) selects the Windows
GUI subsystem only with the `gui` feature. The [application manifest](../../../apps/desktop/windows-app-manifest.xml)
keeps the Tauri common controls dependency and explicitly requests the
launching user's privileges with UI access disabled. The optional `CASHPILOT_BUILD_TAG` reported by the app
does not by itself stamp PE version resources.

Bundling and updater artifacts are disabled. NSIS `currentUser` is a
configuration preference only. WebView2 installation is set to `skip`,
so a runtime must already exist. The [entry point](../../../apps/desktop/src/main.rs)
runs the installed-state takeover, the `--daemon` helper and
`--uninstall-cleanup`. Resume opens the service picker. This portable check
validates none of them.

## Rust installer

[installer/project.nsi](installer/project.nsi) ports the reference setup to the
Rust executable, with the contract above. Its translated strings are
[installer/i18n.nsh](installer/i18n.nsh), generated from the same messages that Cargo embeds in the app.

```sh
cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n            # rewrite
cargo run -p cashpilot-desktop-shell --bin desktop-nsis-i18n -- --check # CI: fail when stale
makensis "-DARG_ARCH=amd64" "-DARG_BINARY=<absolute path to the exe>" "-DINFO_PRODUCTVERSION=4.0.0" "-DOUTFILE=<absolute path>\CashPilot-Desktop-windows-amd64-setup.exe" <absolute path>\packaging\desktop\windows\installer\project.nsi
```

`ARG_ARCH` is `amd64` or `arm64`, the processor the executable is built for. The
setup accepts only a PC with that processor. On another PC it shows where the
downloads are, installs nothing and exits 65.

The setup and the uninstaller end with these codes when they stop early:

| Code | What it means |
| --- | --- |
| 65 | The setup is for the other processor. |
| 66 | An earlier Desktop version does something that this one cannot do yet, or the setup could not find out. |
| 67 | CashPilotClub still runs and could not be closed. Uninstall also: its data were to go, and it is open from another folder or the helper task starts another copy that uses them. |
| 68 | A program file could not be written, replaced or removed: a full disk, or another program uses it. |

With 65 and 66 nothing is changed. With 67 the installed version, its entry, its shortcuts and
its helper task stay. With 68 Windows never lists the new version beside an old program, and
the entry stays while the uninstaller could not remove a program file. The setup writes its files
beside the old ones first, so a full disk leaves the old program whole. The old files go only when
Windows lists the new version. Until then a fault puts them back, and the next setup tidies up
after one that was interrupted: it removes the old files when Windows lists the version that the
installed program itself has, and puts them back when not, also when that program was cut off and
has no version. When another program holds one of these files, it ends with 68. A second setup or
uninstaller at the same time ends with 67.

The uninstall command in the Windows entry always ends with 0. NSIS copies the uninstaller to the
temporary folder, starts the copy and does not wait for it. A script has two ways to know what
came of it:

- Wait until the entry `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\CashPilotDesktop`
  is gone. When the uninstaller stopped early, the entry stays.
- Start `"<folder>\uninstall.exe" /S _?=<folder>`, with `_?=` last and no quotes around it. It ends
  with the codes above, or with 2 when it removed the app but some other parts are left.
  `uninstall.exe` itself stays in the folder then.

The setup and the uninstaller take at most 30 seconds to stop the running copies. The clean-up gives
Docker two minutes to remove the containers. After that it goes on and says that some parts are left.

Pass absolute paths: makensis works from the script's folder. Setup does not install WebView2 (the Tauri configuration says `skip`), so the
runtime must already exist.

[installer_check.ps1](installer_check.ps1) installs the setup on a throwaway
Windows runner (it refuses to run without `CI=true`) and uninstalls it twice:
the default uninstall keeps the data, and `/REMOVEEARNERS /DELETEDATA` removes
it. Before that, a setup built for the other processor must refuse the runner.
A copy that cannot be ended must stop the setup and the uninstaller with 67, a program file
that another program holds with 68, and both must leave everything as it was.
So must a second setup, and a fault while the new files are in place already. The uninstalls run
the command from the Windows entry and wait until the entry is gone.
After the first install the installed application must open and show its page
([open.ps1](open.ps1)), as the portable one does.
Each round checks the files and their processor, both shortcut names, the user entry, the
helper task and its process, and the RunOnce value. The desktop workflow runs
it on every Windows build. Unlike the reference check, it seeds no Docker
containers and no native earner firewall rule yet: the Rust container engine
and native earners are still being ported.
