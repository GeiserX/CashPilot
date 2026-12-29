# Disposable macOS desktop bundle check

Use a native macOS CI runner with Python 3.11+, Xcode command line tools
and a trusted, prebuilt [desktop GUI](../../../apps/desktop/README.md).
The GUI build must have used `MACOSX_DEPLOYMENT_TARGET=12.0`. The check
requires `CI=true` and an absolute, writable `RUNNER_TEMP` directory.
Run from the Rust workspace after the GUI build in a job without secrets.

```sh
python3 packaging/desktop/macos/check.py target/release/cashpilot-desktop
```

The default architecture is the runner's. Pass `--arch arm64` or
`--arch x86_64` to check the expected matrix entry against the runner too.
The input may also be the Tauri CLI executable named `CashPilot Desktop`.
Supply a regular executable file. The check never launches it. Pass
`--out DIR` to keep the checked ZIP in an existing folder.

| Native runner | Required Mach-O slice | Temporary ZIP |
| --- | --- | --- |
| Apple silicon | `arm64` | `CashPilot-Desktop-darwin-arm64.zip` |
| Intel | `x86_64` | `CashPilot-Desktop-darwin-amd64.zip` |

The layout follows CashPilot-Desktop at `26eaf87a`, including the release
workflow, Wails plist and localization script. The check compares the
Tauri configuration with that baseline. It checks the single Mach-O
architecture, executable type, WebKit linkage and minimum macOS version.
WebKit linkage distinguishes the current GUI from the default Cargo stub.
It cannot establish provenance or prove the embedded client works.

The ZIP contains one `cashpilot-desktop.app` with these paths under `Contents`.

- `MacOS/CashPilot Desktop` holds the original executable bytes.
- `Info.plist` uses `com.wails.cashpilot-desktop`, minimum macOS `12.0.0`,
  the workspace version and product name `CashPilotClub Desktop`. The base
  display name matches the filename stem `cashpilot-desktop`.
- `Resources/iconfile.icns` comes from the desktop PNG.
- `Resources/<locale>.lproj/InfoPlist.strings` supplies the product name
  for Base and all 20 declared localizations.

The check unpacks the ZIP with `ditto`, checks the exact directory tree,
compares every file byte for byte and verifies the executable bit. A private
directory under `RUNNER_TEMP` holds the bundle, archive and restored copy.
They are removed on completion or handled failure. The check registers the
restored copy with Launch Services and requires the name macOS then shows to
be `CashPilotClub Desktop`. It leaves Tauri bundling disabled and never
installs, signs or uploads an app.
Any linker-generated ad hoc signature on the input is preserved.

## Before shipping

[sign.sh](sign.sh) signs the checked ZIP with Developer ID Application, the
hardened runtime and a secure timestamp, has Apple notarize it, staples the
ticket and packs the final ZIP. Then it checks that ZIP: version, processor,
signature, ticket and Gatekeeper. A ZIP that fails is not kept. The bundle ID
and the team must be those of an earlier Desktop version, because its keychain
items trust only that pair.

Signing runs only in CI. Any Mac can check a finished ZIP:

```sh
packaging/desktop/macos/sign.sh verify CashPilot-Desktop-darwin-arm64.zip X.Y.Z
```

Release checksums and provenance must cover that final archive. Keep
publication blocked if any step fails.
