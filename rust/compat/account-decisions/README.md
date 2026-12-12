# Offline owner decision replay

Use a disposable runner with no secrets, user data or network access. Prepare
the candidate binary and a frozen Python 3.13 environment in advance. From
the candidate's `rust/` directory run

```sh
../history-reference/.venv/bin/python -IB compat/account-decisions/check.py \
  --source ../history-reference \
  --candidate target/debug/cashpilot-account-decisions-replay
```

The driver checks the application and dependency inputs with the sibling
account-history verifier and checks the digest of `tests/test_account_mapping.py`
at `254ec122f98d9f741be9c400f5fe8b3c86693400`. Each case starts with a fresh
synthetic v22 database from the account-history helper. Fixture workers have
fixed display labels. The pinned handlers and Rust `Service` independently
preview and confirm decisions on separate copies. The two subprocesses start
with empty environments. The Python helper reuses the fixture's isolation hook.

The driver compares account lists, active and pending membership, review dates,
changed days, daily figures, dashboard and latest balances, gains and export
steps. Groups are numbered by first occurrence. Same-day steps retain their
multiplicity. Neither registry IDs nor proposal tokens enter the reports.
The driver reopens both copies to check exact stored rule dates and every
column of the six original closes. It ignores only creation times on additional
closes. A separate connection checks for writes during preview and refusals.

- History starts with 24 USD held and 4 accrued. Approval changes those to
  12 and 2. Legacy streams start at 12 and 4. Successful approvals must fail
  on reuse, including when the approved selection was reordered.
- The owner dependency receives synthetic anonymous, reader and fleet
  principals. Rust checks owner refusal on listing, preview and confirmation.
  The adapter maps these refusals and selection errors to Python status codes.
  Other refusals cover duplicate IDs, a changed owner, scope or selection,
  missing approval, and a third source arriving after preview.
- A trigger aborts the second rule insertion to check transaction rollback.
- A future link and a one-stream split after a historical link take effect
  tomorrow. Two new closes at 13 yield daily balances of 13 and 26 respectively,
  with cumulative gains of 5 and 4. SQLite's current date stays at today, so
  the boundary comparison uses dated figures, gains and exports only.

This exercises service calls, not HTTP transport, session handling or clock
expiry. The fixture uses one provider and exact USD amounts. Rerun if the
fixture crosses UTC midnight. Static checks alone establish no runtime parity.
