# Synthetic heartbeat adapter

`cashpilot-heartbeat-api` exercises `POST /api/workers/heartbeat` in memory.
Use invented observations and a fresh disposable registry for each scenario.
Keep this router out of production.

## Running a scenario

1. Call `routes(Registry::new(first_id), ui_version, account)` once. Clones
   of the returned Axum router share the same ID allocation. The account
   supplies synthetic USD readings and the set of shared platforms.
2. Supply a trusted `Caller { client_id, activity }` from the harness. Bind
   it independently to the channel or insert it into the Tower request
   extensions. Never derive this value from the report. The effective report
   ID is its nonempty `client_id`, falling back to `name`. A display name
   can change without changing the worker ID.
3. Feed a bounded Tokio channel from `cashpilot_heartbeat::Reporter`. For
   each received `Attempt`, await `deliver(&router, Some(caller.clone()), attempt)`.
   This serializes the typed report, runs a JSON request via Tower
   `oneshot` and sends the decoded activity and earnings back on the
   original reply channel. Already cancelled attempts are skipped.
4. For direct Tower requests, read the fleet reply from the JSON body and
   the `Receipt` from the response extensions. The receipt carries the
   effective client ID, inventory completeness, reference version and
   version skew. These fields stay outside the HTTP payload.

`ActivityMode::Disabled` returns the default fleet setting. Both `Accept`
and `Retry` enable activity. They return `stored: true` and `stored: false`
respectively only when a window was sent. This simulates the result of a
write. No activity data is retained. The reporter decides which pending
sequence an acknowledgment can clear.

Missing caller state yields 401. A blank caller ID, an identity mismatch or
a requested identity move yields 403. The adapter checks identity before
registry mutation. An empty report identity yields 400 and invalid JSON
or schema yields 422. Axum enforces its JSON media type and request size
limits. The bridge caps replies at 2 MiB and maps 401 and 403 to their
typed delivery failures. Other failures use `DeliveryFailed::Connection`.

## Coverage and limits

The reference is CashPilot `c3c833f4`, `app/main.py` and the heartbeat
cases in `rust/compat/fleet`. The Rust interfaces are from `01ca35635`
with `Serialize` added to `cashpilot_fleet::worker::Heartbeat`.
`tests/router.rs` replays the pinned requests and checks the body, ID
stability and inventory metadata. `tests/channel.rs` uses paused Tokio
time to exercise worker retries and Desktop's handling of absent earnings,
unmeasured platforms and measured zero.

Only the fixture's worker and Desktop projections are covered. The adapter
has no authentication, enrollment, persistence, listener or external I/O.
URLs and feature names in the fixture remain inert data. There is no
command execution, device migration, live collection, translated error
body or reconciliation side effect.

## Hosted checks

Run from the integrated Rust workspace after the workspace lockfile includes
this crate and the shared heartbeat type derives `Serialize`.

```sh
cargo fmt -p cashpilot-heartbeat-api -- --check
cargo test --locked -p cashpilot-heartbeat-api
cargo clippy --locked -p cashpilot-heartbeat-api --all-targets -- -D warnings
```
