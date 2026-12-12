# Server GET replay

Run from the integrated candidate's `reviewed/rust/` directory on a disposable
offline Linux runner. Prepare stable Rust, the integrated lockfile, cached
dependencies and the pinned server's Python 3.13 virtual environment first.
The candidate's shipped `services/` and `app/i18n/` must remain beside `rust/`
at the build location. The catalog router uses those files at run time.

Use a trusted sibling `server/` export of CashPilot
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`. The checker verifies a SHA-256
manifest of the application Python files, English messages, service YAML and
JSON files, pyproject.toml and uv.lock before importing the app. It works
without repository metadata. The manifest hashes sorted lines containing the
file's SHA-256 hex digest, two spaces, its relative POSIX path and a newline.

## CI commands

```sh
cargo fmt --check -p cashpilot-server-http-replay
cargo clippy --locked --offline --no-deps -p cashpilot-server-http-replay --all-targets -- -D warnings
cargo test --locked --offline -p cashpilot-server-http-replay
cargo build --locked --offline -p cashpilot-server-http-replay
../../server/.venv/bin/python -IB compat/server-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-server-http-replay
```

The default `--suite ready` selects 73 GETs. This is the intended CI set,
pending execution on the integrated workspace. Each group accepts a separate
`--group` filter.

| Group | Ready GETs | Coverage under /api/ |
| --- | ---: | --- |
| catalog | 7 | Full ordered services list, deployed reader view, missing slug, denied collector metadata |
| readings | 13 | Earnings, never-fetched exchange rates, unknown producer, redacted query errors, per-node access |
| fleet-summary | 14 | Fleet counts, usage day clamps and bucket widths, duplicate and malformed query values, invalid egress flag |
| activity | 22 | Audit, summary windows, container selection, invalid days and missing worker |
| payout-registry | 8 | Empty injected service set, summary counts, balances and receipts |
| updates | 9 | Unknown release, no online worker, malformed worker ID and image update defaults |

Each of the nine core paths covers successful access, no caller, fleet and
reader roles. Owner-only core paths also reject viewers and writers. The
checker requires the expected status and JSON content type on both sides,
then compares complete decoded bodies. Object order is ignored. Number
spellings compare by decimal value. Array order, booleans, nulls, strings and
missing fields remain distinct. Duplicate keys and non-finite values fail.
The first difference per request includes its JSON path.

### Incomplete cases

Run separately to see potential differences. The same strict checks apply and
a mismatch exits nonzero. Use `--suite all` to combine both sets.

```sh
../../server/.venv/bin/python -IB compat/server-http/check.py --source ../../server --suite incomplete
```

Three additional cases compare enriched available services, Bitping detail
and collector metadata, including derived policy fields. Three combine a
malformed query with a denied caller on audit, activity summary and update
info. The pinned handlers validate these query parameters before their inline
role guard. The candidate may return a role error first.

## Protocol and limits

The executable takes one JSON array on stdin, for example

```json
[{"group":"fleet-summary","path":"/api/fleet/summary","role":"reader"},
 {"group":"activity","path":"/api/audit","role":null}]
```

It emits one ordered array of `[status, content_type, body_text]` triples.
Each GET creates only the selected crate's router, with an empty fixture and
a trusted caller of UID 1 when the role is present. Tower tests check that
requests cannot fall through to another group or retain an earlier caller.

The reference runs the same batch through HTTPX ASGI transport without
lifespan startup. It replaces user lookup, configuration and the registry's
service observation. The catalog uses the pinned tree. Usage and activity
windows end at Unix time zero. The quote cache clock is past the stale
threshold. SQLite uses a fresh in-memory schema in query-only mode during
requests. A private temporary home holds import-time state. The reference
audit hook refuses network connections, DNS, listeners, external processes
and disk databases. Use trusted inputs and a runner without secrets.

This covers English GETs with empty operational data. Populated ledgers,
worker and activity rows, payout destinations, update feeds, real identity
resolution, writes, provider integrations, production routing and headers
beyond Content-Type are outside the replay.
