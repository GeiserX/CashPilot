# Disposable server demo

From the Rust workspace, run
`cargo run --locked -p cashpilot-server --features demo -- --disposable`.
Use the loopback origin printed for `/api/health`. Health depends only on
the optional health observation and returns 503 without one.

The demo reads one reopened synthetic SQLite database at startup. The
localized page at `/_demo`, its data at `/_demo/dashboard.json`, and these
GETs share that snapshot through 1970-01-02 UTC.

| Path | Example result |
| --- | --- |
| `/_demo/api/earnings/summary` | 6.25 USD total, unknown worker and payout observations |
| `/_demo/api/earnings/daily?days=2` | 0 and 6.25 USD |
| `/_demo/api/earnings/breakdown` | Grass in GRASS and Repocket in USD |
| `/_demo/api/earnings/history?period=all` | Three closes including Repocket's opening zero |
| `/_demo/api/earnings/income.csv` | One Repocket gain with no payouts |

Only HTML uses the language cookie or `Accept-Language`. The CSV handler
uses a fixed synthetic owner and discards audit events. There is no
authentication or user data. The default build omits the entire demo.
Neither build mounts these GETs at `/api/earnings`.
