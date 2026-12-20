# Desktop package checks

These checks run against uninstalled GUI builds of the offline desktop
client. Each platform stages the existing distribution names in temporary
storage. No native executable, archive or installer is published.

| Platform | Coverage |
| --- | --- |
| [Linux x64](linux/README.md) | Verify a one-file tarball, restore its permissions and invoke the malformed flag guard. |
| [Windows x64](windows/README.md) | Inspect the portable executable, its GUI subsystem, version resource and application manifest. |
| [macOS](macos/README.md) | Check one native architecture, the macOS 12 minimum, bundle identity, localized names and ZIP contents. |

The [desktop workflow](../../../.github/workflows/rust-desktop.yml) builds
one shared WASM client for Linux and Windows. Only the front-end files are
retained as an intermediate job artifact, for one day. The Linux window
check launches the original GUI from the same build in a temporary display.
It checks the dashboard, passes a resume request to the running instance,
then opens a fresh instance directly on the service picker. The outer
timeout bounds the whole session.

The [workspace workflow](../../../.github/workflows/rust.yml) checks the
native macOS bundle on the standard hosted runner. An architecture missing
from the runner pool still needs its own validation before cutover.

The Windows job also builds the [per-user setup](windows/README.md#rust-installer)
and runs its install and uninstall check.

No check here exercises signing, notarization or service installation. Keep
current release workflows and installed clients in place while those upgrade
paths remain open.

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
