# Offline account mapping workflow

Keep one `cashpilot_account_workflow::Workflow<C>` per review session. The
trusted host supplies an idle, journaled SQLite connection to a synthetic
v22 server store, a UTC clock and the current caller on every action.
Migrate a v21 copy separately with `cashpilot_account_schema::upgrade`.
The workflow owns the connection through the decision service.

## Host API

`Caller`, `Clock`, `Scope` and `Figures` are re-exported. A closure returning
UTC Unix seconds implements `Clock`. Only `Caller::Owner(id)` with a positive
ID may use the workflow. Resolve the caller again when a button is pressed.

```rust,ignore
impl<C: Clock> Workflow<C> {
    pub fn open(db: Connection, clock: C) -> Self
    pub fn list(&mut self, caller: Caller) -> Result<Vec<Row>, Error>
    pub fn preview(&mut self, caller: Caller, rows: &[RowHandle], scope: Scope)
        -> Result<Preview, Error>
    pub fn cancel(&mut self, caller: Caller, proposal: Proposal) -> Result<(), Error>
    pub fn confirm(&mut self, caller: Caller, proposal: Proposal, accepted: bool)
        -> Result<(), Error>
}
```

1. Call `list`. Give each row a display ordinal and retain its opaque
   `handle`. Rows show platform, source (`Server` or `Worker`), legacy and
   retirement flags, first and last UTC dates, latest balance and currency.
   Equal `group` numbers within one list denote a common active rule.
   `None` means no active rule. `pending` shows the next group and effective
   date using the same numbering. The numbers can change on refresh.
2. Pass 1 to 256 distinct handles for one platform to `preview`. A single
   row can split from its current group. The returned `selected` handles
   preserve input order. Show the `scope`, `effective_date`, platform totals
   `before` and `after`, and `changes: Vec<Change>`. Each change includes
   `date`, `before` and `after` for that day. Dates use UTC YYYY-MM-DD.
   Each `Figures` contains native balances and accrued amounts by currency,
   optional accrued USD and an unpriced flag. Missing USD differs from zero.
3. `Scope::History` replaces the selected timelines for all dates, including
   future backfills. Its displayed start is the first retained platform day.
   `Scope::Future` starts tomorrow UTC, replacing scheduled decisions from
   then on. Today's totals stay the same and the change list is empty.
4. Keep the returned `proposal` with the displayed review. Cancel it when
   editing the selection or scope or dismissing the review. Only call
   `confirm` with `true` after explicit acceptance of that review. The
   workflow uses the selection stored privately at preview time. A successful
   confirmation writes only account rules. Refresh the list afterwards.

## Invalidation and limits

- Each list attempt clears prior state. A changed or unauthorized caller
  invalidates the session. A new preview attempt drops any previous review,
  even on failure. Visible changes to the selected platform between listing
  and review require a refresh. Invalid or missing selections can also fail
  during resolution.
- A stale proposal cannot cancel or confirm a newer one. Cancellation and
  declined confirmation consume the matching review. An accepted attempt
  consumes the list and review even on error. Obtain a fresh list and review
  before retrying. No automatic retry or approval takes place.
- The decision service checks the platform revision under a write lock and
  rejects clock rollback, elapsed time over 900 seconds or a new UTC day.
  It compares snapshot contents, so an exact revert can go undetected.
  Preview replays retained history in memory and reads the account list
  again. Run synchronous calls where that cost is acceptable.
- Handles and proposals are process-local values. Discard them on restart.
  Worker labels, registry keys, local UUIDs and canonical keys stay private.
  Workers with identical visible details may be indistinguishable apart
  from row position. The host must supply trusted platform and currency
  fields. There is no UI, authentication, transport or persistent audit log.
- Errors are `OwnerRequired`, `StaleList`, `InvalidSelection`, `StaleProposal`,
  `NotApproved` or `Unavailable`. The last includes storage, clock and
  malformed history errors. Internal diagnostics do not reach the UI.

The integration tests migrate temporary synthetic stores. Two sources with
the same local UUID and closes of 10, 11 and 12 USD each hold 24 USD and
accrue 4 USD independently. A historical link yields 12 USD held and 2 USD
accrued while retaining every column of all six raw rows. Other cases cover
a future link, cancellation of a split, stale actions, disclosure of private
keys, changed history and transaction rollback.
