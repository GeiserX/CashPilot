# SQLite payout ledgers

Use private synthetic databases only. This blocking crate receives open handles
and a caller-supplied `chrono::DateTime<Utc>` for each timestamped operation.
It opens no files, runs no migration and reads no system clock.

## Inputs and dates

Prepare `cashpilot_payouts::manual::Manual` with `prepare`, the corresponding
`Origin`, service policy, balance currency, intended calendar day for today
and fresh rates. Pass the resulting `Entry` and platform slug to `add_manual`.
The caller owns service lookup, validation of the calendar against today and
currency selection. The store rejects blank platforms or units and nonpositive
or nonfinite amounts. A missing quote stays unpriced.

- Server uses the explicit calendar day at `12:00:00`, even for an explicit
  choice of today. An omitted day uses the UTC insertion timestamp. Both set
  `confirmed_at` to insertion time. Reads preserve the first ten characters of
  `detected_at` as the day without applying a time zone conversion.
- Desktop stores `Entry.paid_on` directly as `YYYY-MM-DD`. For an omitted date
  the prepared day controls the default. Supply the UTC day to reproduce the
  Go default or the user's local day for local calendar entry. The independent
  `created_at` stamp uses UTC RFC3339Nano. Invalid Desktop rates become NULL.

## Server

Use a dedicated `rusqlite::Connection` migrated by `cashpilot-store-server`
(version 21, `SkipForCompatibility`). Configure the busy timeout on the handle.
The rules follow CashPilot `c3c833f4`, `app/database.py`.

- Pass a `cashpilot_payouts::detect` result to `server::record_probable` with
  currency, recorded USD quote, optional synthetic `Account` snapshot and time.
  It returns `Some(id)` for a new pending question or `None` for an existing
  question on this platform or a stale snapshot. The snapshot compares the
  config key, value and nullable revision atomically and enables millisecond
  detection stamps. Other server stamps use seconds.
- `server::add_manual` returns a confirmed ID or `Error::Pending(id)` when
  there is an outstanding question. The check and insert share one immediate
  transaction. `server::confirm` records a human answer and method once.
  `server::reject` removes a pending row entirely. `server::delete_confirmed`
  removes a confirmed row. These three return false for absent or ineligible IDs.
- `server::withdraw_recovered` takes the rise since the previous observation,
  window in hours (normally 24), optional unit and optional account snapshot.
  It removes a fully recovered recent pending drop and its matching durable
  payout alerts in one immediate transaction. Supply a dedicated, idle mutable
  handle for recovery and manual insertion. Other writes are single statements.
  The caller handles alert creation and retirement after a human answer, as
  in `app/main.py`, plus any in-memory notifications and authorization.
- `server::list(db, platform, confirmed_only)` orders by detection descending.
  `server::confirmed_in_range(db, start, end)` orders by detection then ID
  ascending. It materializes the inclusive export window in memory.

## Desktop

Pass an existing `cashpilot_store_desktop::Store`. The rules follow
CashPilot-Desktop `26eaf87a`, `internal/store/payouts.go` and
`internal/store/store.go::validFxRate`. Every row is manual and confirmed.
`desktop::add_manual` returns the stored record. `desktop::delete` returns
whether it removed the ID. Both use `Store::write` for busy retries.
`desktop::list(store, platform)` orders by day and ID descending.
`desktop::list_in_range(store, start, end)` uses inclusive bounds in ascending
day and ID order, with `None` for an open start.

Both list APIs accept an empty platform for all services. Read failures and
malformed calendar days propagate as errors. Use `Record::as_payout` for
the shared lifetime and totals functions. Keep an unreadable ledger unknown.
The schemas carry no account IDs. The adapter rejects tagged payout tables
and mismatched version stamps. Keep schemas stable while using the handles.

## Hosted verification

Place this crate under the Rust workspace's existing `crates/*` glob and
refresh the shared lockfile offline. All dependencies are already used in
the pinned workspace. Run on hosted Linux with dependencies cached.

```sh
cargo fmt --check -p cashpilot-payout-store
cargo test --locked --offline -p cashpilot-payout-store
```

The synthetic tests in `tests/ledger.rs` cite the corresponding source cases
and use temporary databases created by both Rust migration adapters.
