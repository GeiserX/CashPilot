# Disposable demo HTTP replay

Use a trusted, offline hosted Linux runner with no secrets or persisted checkout
credentials. Prepare Python 3.13 with the reference's frozen dependencies and
cache the Rust dependencies before going offline. From the candidate's
`rust/` directory, use a clean CashPilot reference at
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`.

```sh
cargo build --locked --offline -p cashpilot-server --features demo
../reference/.venv/bin/python -IB compat/demo-http/check.py \
  --source ../reference --candidate target/debug/cashpilot-server
```

The [server manifest](../server-http/check.py) verifies the Python inputs.
The [earnings](../earnings-http/reference.py) and
[income](../income-http/reference.py) adapters run the pinned ASGI handlers
in separate processes with private SQLite fixtures. Both see 1970-01-02 UTC,
Repocket rising from USD 0 to 6.25 and one Grass reading of 420 GRASS.
Earnings has no catalog or rates and treats workers and payouts as unknown.
The USD export uses two non-pool bandwidth services and no payouts. The
adapters inject synthetic viewer and owner roles internally. Requests carry
no sessions or credentials.

One `--disposable` process serves all five default GETs under
`/_demo/api/earnings/`. The checker compares status, content type and full
JSON for `summary`, `daily`, `breakdown` and `history`. JSON numbers compare
by decimal value. Array order is strict. History sorts by descending date
then platform, breakdown by descending balance. This fixture has no ties
on those keys. For `income.csv` the checker also compares disposition, cache
policy and every UTF-8 byte including CRLF. The five ordinary routes and
`/api/earnings` with and without a trailing slash must return 404.

Only the announced IPv4 loopback port is used. The client follows no
redirects, accepts no cookies and uses no proxy. Each reference has a
90-second timeout. Startup and HTTP checks share a 15-second deadline,
with a three-second socket timeout. Cleanup terminates and reaps the server,
kills it if shutdown exceeds three seconds and discards temporary data.
Run trusted binaries on an isolated runner. This checks observable demo
responses only. It cannot establish internal snapshot reuse, audit delivery,
authentication, production routing or behavior with other data or query
parameters.
