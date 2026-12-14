# Worker earnings import replay for #1326

Run from `rust/` in the Linux account history job. Use its trusted
`../history-reference` checkout at
`2391fbcf78073e44a4550a60c1a745b3553a98a5` with persisted checkout
credentials disabled. Use a disposable runner without secrets or user data.
Prepare the frozen environment once with the history job and build the replay.

```sh
uv sync --frozen --project ../history-reference --python 3.13 --no-install-project
cargo build --locked -p cashpilot-account-import-replay
```

Disable network access for the comparison.

```sh
../history-reference/.venv/bin/python -IB compat/account-import/check.py \
  --source ../history-reference \
  --candidate target/debug/cashpilot-account-import-replay
```

The driver uses the [history fixture](../account-history/README.md) to
verify the Python source and dependency digest, create the six-close
`separate` database and check its fingerprint. Python and Rust each start
with a private copy of that closed v22 database. Both processes start
with empty environments. The Python helper uses the history audit hook
and temporary data paths. It disables fleet key resolution at import time.
The application may initialize disposable local signing material.

The helper validates each JSON body with `EarningsImport` and calls
`api_worker_earnings_import` directly. It supplies the pre-confirmed worker
result only for the independently specified fixture caller. No request,
headers or credentials enter the handler. Rust passes the same caller and
JSON to `cashpilot_account_transfer::receive`. Both catalogs contain only
`grass`.

After each request the driver compares the entire success object, including
ordered skipped slugs, and uses a separate SQLite reader to compare every
committed close in row ID order. All six seed rows must remain intact.
The comparison omits only the write time for new closes and the random
registry IDs for source accounts. It keeps the raw currency, quote, account
ID, source and retirement flag. Any mismatch or process error fails the run.

The sequence covers omitted readings, repeated unknown and blank slugs,
padded client IDs, slugs and dates, exact retries, duplicate updates in one
batch, multiple local IDs on one day, the same ID on two clients, and a
legacy close alongside tagged ones. It also exercises padded and empty
currencies, absent USD quotes and a zero quote. These values are compared
as stored even when dashboard totals would agree.

This checks successful imports only. It excludes HTTP middleware, caller
verification, enrollment, rejected bodies, node settlement, concurrent
writers, desktop checkpoints and failure recovery.
