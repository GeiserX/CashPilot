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

No check here exercises signing, notarization, service installation, the
Windows installer or uninstall cleanup. Keep current release workflows and
installed clients in place while those upgrade paths remain open.
