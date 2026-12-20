# cashpilot-desktop-shell

The window-side rules of CashPilotClub Desktop, ported from CashPilot-Desktop 2.x:

- `helper`: install, remove and read the background helper, and move an older
  helper onto the copy the user opened (`helper-run.json` records what runs).
- `release`: the once-a-day check for a newer CashPilotClub release with Desktop
  downloads, and the note the window shows until the user closes it.
- `nsis`: the generator for the Windows setup's translated strings
  (`desktop-nsis-i18n`).
- `provenance`: `desktop-provenancecheck`, which checks that a release's build
  attestation covers every file in its `SHA256SUMS`.

`apps/desktop` wires these into its Tauri commands.
