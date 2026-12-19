# Go Desktop 2.4.0 SQLite Fixture

This directory holds a real SQLite database (`cashpilot-desktop.db`) created by
Go Desktop 2.4.0's `internal/store.Open` and `internal/store.Close` at pinned
`GeiserX/CashPilot-Desktop` commit `25918aafceb41cc288887eff348ba5c99922fd7f`.

## Contents

- Full Go Desktop 2.4.0 schema (`obligation_anchors`, `securevm_sweeps.late`,
  `earnings_accounts`, `earnings_imports`, `earnings.account_id`, and all
  baseline tables and indexes).
- Two account-specific obligation clocks in `obligation_anchors`:
  - `("alpha-service", "monthly-checkin", "acct-alpha", "2026-01-10", 0)`
  - `("alpha-service", "monthly-checkin", "acct-beta", "2026-02-14", 1)`
- One completed Secure VM sweep with a pending late slug in `securevm_sweeps`:
  - `install_id="install-240-fixture"`, `done=1`, `late='["late-earner"]'`
- No credentials or secrets (synthetic all-zero 32-byte test provider only,
  never touches the host OS keyring).

## Regenerating

The generator builds offline: it sets `GOTOOLCHAIN=local` and `GOPROXY=off`, so the
checkout and the Go module cache must be ready first.

1. Check out the pinned commit:
   `git clone https://github.com/GeiserX/CashPilot-Desktop && git -C CashPilot-Desktop checkout 25918aafceb41cc288887eff348ba5c99922fd7f`.
2. Install Go 1.26.0 or later as the local `go` (the module prefers Go 1.26.12).
3. Fill the module cache while online, from the CashPilot root: `(cd CashPilot-Desktop && go mod download)`.
   The subshell keeps you in the CashPilot root for the next step.

```sh
python3 rust/compat/fixtures/desktop-240/generate.py /path/to/CashPilot-Desktop
```
