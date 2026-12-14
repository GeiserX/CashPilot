# Offline account history transfer

This crate adapts Desktop #553 (`upstream_accounts.go`, `upstream_client.go`
and `internal/upstream/import.go`) for synthetic SQLite files. It has no
network client, credential access, pairing store or background task.

## Host contract

1. Use `Store::open_with_accounts` on a private Desktop copy to run the
   baseline and account migrations in one locked transaction. Close the
   store and open a dedicated SQLite connection for transfer. Prepare a
   separate v21 server copy with `cashpilot_account_schema::upgrade`.
   Use idle, journaled connections.
2. Call `push` after a successful heartbeat. Supply UTC Unix seconds, a
   target and client ID, and three facts from the heartbeat. Desktop must
   have sent its own worker key, received no replacement, and seen
   `earnings_account_ids`. Only presence flags enter this API.
3. Serialize pushes per Desktop file across processes, as the Go host does
   with its import lock. The `current` callback must check the original
   pairing revision, suspension and cancellation before each chunk and
   before confirmation. The host owns target validation and failure policy.
4. The injected `send` callback receives the normalized target plus
   `/api/workers/earnings-import` and JSON bytes. Return a successful
   response body or an error. For a local round trip, call
   `receive(&mut server, source, catalog, now_unix, body)` inside it.
   The trusted host chooses the worker source independently of `client_id`
   and supplies the accepted slugs. The trimmed client ID must agree with
   the trusted source. An omitted or empty currency defaults to USD.

## Acknowledgements and retries

Desktop snapshots 400 days of tagged daily closes and sends up to 1,000
readings per request. Only the local UUID, slug, date, balance, optional
unit and captured quote accompany the client ID. Pool hashes stay local.
Malformed local UUIDs and nonfinite balances fail before sending. The
server rejects unknown request fields, including a client-supplied source,
and accepts up to 2,000 readings. An omitted ID on an incoming legacy
reading stays unassigned. Desktop leaves unassigned history in place.
The separate one-time legacy upload is outside this crate.

Each server request commits independently through
`cashpilot_account_readings::import_worker`. A successful reply must have
status `ok` and account for every row. As in Desktop, an explicitly
skipped unknown provider accounts for every occurrence of its slug in
that chunk. Those rows count as skipped and will not be retried after
confirmation. A short or excessive count, failed request, invalid reply,
changed pairing or SQLite error leaves the previous checkpoint intact.
A filtered snapshot can advance without sending an empty request.

A retry reads the latest pending closes. Server upserts use platform,
host source, local account and UTC day, so a lost reply cannot create a
duplicate close. An unpriced replay can refresh the write timestamp.
The checkpoint covers only the original snapshot bound. Later inserts
remain pending. There is no distributed transaction, cross-process lock
or persistent request queue in this crate.

## Limits and test cases

The receiver uses the existing balance writer. It excludes node settlement
and inherits the writer's validation of dates, UUIDs and supported readings.
Requests and responses are buffered in memory. Responses over 1 MiB are
rejected. The host must bound incoming request bytes before decoding.

[Integration tests](tests/transfer.rs) use temporary files to exercise
gating, JSON field selection, concurrent collection, partial replies,
lost acknowledgements, storage failures and replay. Two workers with
identical local IDs each send three daily closes. The tests check for
24 USD held and 4 accrued before owner approval, then 12 held and 2
accrued after a historical link and read-only reopen. All six raw closes
remain in the server store.

[Collector replay](tests/collection.rs) follows recorded Repocket responses
from the parser through the upgraded Desktop store and dashboard. It then
reopens the server after an incomplete acknowledgement and after retry.
The same-day zero replaces the earlier balance. Untagged history stays on
Desktop, and a retry preserves two closes and a 6.25 USD balance.

The local collection test replays the same Repocket series through the v22
server writer and the Desktop store. It checks that a mirrored import remains
distinct through cancellation, then verifies the approved totals and all six
raw closes after reopening and correcting the two sources independently.
