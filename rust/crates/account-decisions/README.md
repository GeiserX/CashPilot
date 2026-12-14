# SQLite account decisions

This crate follows the account mapping routes and tests at CashPilot
`254ec12`. The host supplies an idle, journaled SQLite connection to a
trusted synthetic v22 server store. Upgrade a v21 copy separately with
`cashpilot_account_schema::upgrade`. The service never migrates on read.

1. Borrow the connection with `Service::new(&mut db, clock)` or transfer it
   to `OwnedService::open(db, clock)`. A closure returning UTC Unix
   seconds implements `Clock`. Pass a trusted `Caller::Owner(uid)` with a
   positive ID for listing, preview and confirmation.
2. Call `accounts` and select 1 to 256 distinct registry IDs on one platform.
   Each ID represents a platform, source and local UUIDv4 triple. An empty
   local ID represents legacy history. Matching UUIDs on different sources
   remain separate. Selecting one stream can split it from a group.
3. Call `preview` and display `Preview::review()`. The read transaction uses
   `cashpilot_account_history::load` and the shared earnings ledger for
   current figures and daily changes. No proposal is written to SQLite.
4. After explicit approval, call `confirm` on the same service with the same
   owner, selection, mutable preview and `true`. Order is immaterial. Drop a
   cancelled preview. A successful commit consumes the proposal.

Confirmation takes an immediate transaction and checks a SHA-256 digest
of every raw earnings column, registration and timeline on the platform,
including hidden closes and pending rules. It samples the clock under the
write lock. The proposal expires after 900 seconds or at the next UTC
midnight, whichever comes first. A clock earlier than issuance also fails.
Writes to another platform do not invalidate the proposal.

Only `account_rules` changes. History replaces selected timelines from
`0001-01-01`, covering later backfills. The review shows the first retained
day. Future replaces selected rules from tomorrow UTC, preserving earlier
intervals. Each decision generates one new random group shared by all
selected streams. The account list shows the active and next pending rule.

## Native host API

Keep one `OwnedService<C>` across calls and retain each `Preview` until
approval or cancellation. Opening a second service on the same database
creates a separate issuer that cannot confirm the first service's previews.
The constructor takes an already open `rusqlite::Connection`. Each operation
checks the schema inside its own transaction. `OwnedService<C>` is `Send`
when `C: Clock + Send`, and `Preview` is `Send`. Calls require exclusive
access to the service.

```rust,ignore
impl<'db, C: Clock> Service<'db, C> {
    pub fn new(db: &'db mut Connection, clock: C) -> Self;
}

impl<C: Clock> OwnedService<C> {
    pub fn open(db: Connection, clock: C) -> Self;
}

// Both service types expose these methods.
pub fn accounts(&mut self, caller: Caller) -> Result<Vec<Account>, Error>;
pub fn preview(&mut self, caller: Caller, selection: &Selection) -> Result<Preview, Error>;
pub fn confirm(
    &mut self,
    caller: Caller,
    selection: &Selection,
    preview: &mut Preview,
    approve: bool,
) -> Result<(), Error>;
```

## Verification and limits

The integration tests use temporary SQLite files with a minimal v21 schema
and the shared upgrade. Two sources each closing at 10, 11 and 12 USD
yield 24 held and 4 accrued. After a historical link, reopening yields 12
held and 2 accrued with all six rows intact. Cases include a read-only
preview, denial, expiry, a competing writer, scheduled links and splits,
and rollback on the second insert.

- The host resolves identity, role and time. There is no transport, wire
  token, authentication, collector or import path. Previews are private
  process values tied to one service instance. Recreate them after restart.
- The ledger loads all retained platforms into memory. Malformed history
  can block preview. Listing and review use closes through today. Future
  rows still participate in the revision check. The shared ledger reports
  missing priced gains as `None` and unpriced data as a flag.
- The revision compares snapshot contents. A change reverted exactly
  before confirmation is indistinguishable from no change. There is no
  persistent revision counter or audit log. Use the trusted server schema
  without custom triggers that rewrite data.
