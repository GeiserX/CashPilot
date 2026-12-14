# Desktop pool replay

Compare the Rust pool reader, active selection and Desktop income CSV with
CashPilot-Desktop [#553](https://github.com/GeiserX/CashPilot-Desktop/pull/553)
at `968759f19db9b2c45f8f99561a05dea6d0df57ad`.

## Run offline

Use a disposable runner with Python 3.11 or later, Go 1.26.12, stable Rust,
a local copy of the pinned Desktop source and populated Go and Cargo caches.
Point `GOMODCACHE` at the absolute path of the Go module cache if it is
outside the default GOPATH. Disable networking and supply no user data,
credentials or secrets. From the Rust workspace, with the Desktop source in
`../desktop-accounts-reference`, run

```sh
cargo build --offline --locked -p cashpilot-desktop-pools-replay
python3 -IB compat/desktop-pools/check.py \
  --source ../desktop-accounts-reference \
  --candidate target/debug/cashpilot-desktop-pools-replay
```

The driver reports one line per matching date range. A source mismatch,
process failure, unexpected fixture result or comparison failure exits nonzero.

## Reference and fixture

The driver verifies a SHA-256 digest over filenames and file contents for the
module files, application selection and export sources, and production Go
files of the required internal packages. It compiles the copied income export
package and one overlay test under a private temporary directory. Go workspace
discovery, downloads and toolchain switching are disabled. The overlay adds a
SQL-only store constructor and freezes the lower-bound clock in
`ListPoolBalances` at 2025-03-05. Its 30-day window covers the entire fixture.

Go migrates a fresh SQLite file. The driver inserts the synthetic rows, closes
the file and copies it to the Rust working directory. Each request runs in
fresh processes and the driver checks both copies for changes to the stored
fixture fields. The two assigned accounts have fixed synthetic UUIDs. The
pool labels are `red`, `blue` and the empty string. No address derivation,
keyring, wallet, collector or remote rate lookup runs.

## Comparisons

- Go returns every successful observation, ordered by UTC day and insert ID.
  The test applies the inclusive end day after the Go read. Rust passes that
  day directly to `load_pool`. The driver compares platform, account, label,
  day, balance, currency and optional USD quote. It checks the implicit
  Desktop source and absent cumulative earnings. Go omits IDs, so the driver
  recovers each ID by a unique fixture match and checks the full order.
- For each provider and cutoff the overlay runs the successful selection
  branch copied from `app.go`. The driver checks the branch against the pin.
  It compares the full selected observation for both labels, an unknown
  label and the empty selector. This exercises selection across accounts
  without starting the application.
- Go feeds `ListIncomeDailyReadings` into `BuildCSV`. Rust supplies
  `income_steps` from all observations through the cutoff to the Desktop
  export request. Both use USD, with no payouts. The driver checks the
  expected accrual amounts and compares the complete UTF-8 bytes including
  the header, field order, missing prices and CRLF line endings.

The six windows cover same-day switches and returns, a return after a gap,
pre-window opening balances, two providers, shared labels, unassigned rows,
a UTC offset, late inserts, failed reads, a currency change and a balance
drop. This replay covers stored observations and projection only. It does
not exercise collection, configuration, payouts, UI or concurrent writes.
