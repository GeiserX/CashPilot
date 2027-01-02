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

The Rust migration tests open a copy of this database. They check the
obligation clocks and pending sweep, then reject copies with either one
damaged. From the root of the repository, run
`cargo test --manifest-path rust/Cargo.toml -p cashpilot-store-desktop --test migration go_240`.
