# Preferences and mode HTTP replay

Compare the English responses for GET and POST `/api/preferences` and GET
`/api/mode` from the CashPilot Python server at
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` with the integrated
`cashpilot-preferences-api` router. The checker verifies a SHA-256 digest
of the paths and contents of `app/**/*.py`, `app/**/*.json`, `pyproject.toml`
and `uv.lock` before importing the reference. This also works with an
unpacked source archive. Use trusted, clean sources and a preinstalled
environment matching the pinned dependencies.

## Offline CI

Use a disposable Linux runner without network access, secrets, checkout
credentials or production mounts. Prepare sibling directories `reviewed/`
and `server/`, stable Rust with Clippy and rustfmt, a populated Cargo cache,
the integrated workspace lockfile and the pinned Python 3.13 environment
at `server/.venv`. From `reviewed/rust/` run

```sh
cargo fmt --check -p cashpilot-preferences-http-replay
cargo clippy --locked --offline -p cashpilot-preferences-http-replay --all-targets -- -D warnings
cargo build --locked --offline -p cashpilot-preferences-http-replay
../../server/.venv/bin/python -IB compat/preferences-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-preferences-http-replay
```

Each process receives the same sequence over stdin and keeps its own
temporary SQLite file through all 42 requests. Python initializes the
server schema and Rust migrates an empty file with credential conversion
skipped. Both load the three synthetic users in `seed.sql` with empty
password fields. The SQLite clock starts at 2024-03-01 01:30:00 UTC and
advances one second per probe. The checker independently tracks each
user's first and most recent successful save.

| Probes | Coverage |
| --- | --- |
| 1–9 | Anonymous, reader and fleet callers on all three routes, including denial before field validation |
| 10–16 | UID zero defaults and save rejection, validation order, owner mode, fresh preferences and first theme-only save |
| 17–21 | Setup completion, Unicode categories with duplicates, timezone, supported `pt-BR`, omitted and null fields, ignored extra field |
| 22–26 | Viewer defaults, setup with `ja`, mode and isolation from the owner |
| 27–33 | Setup, theme and locale validation order, multiple field errors, null and array bodies, unchanged stored row |
| 34–37 | Restore browser language with `auto`, then explicitly clear setup completion |
| 38–42 | Empty insert, writer completion with a coercible Boolean string, viewer isolation after further edits |

The checker requires the expected status, `application/json` and matching
full decoded bodies, including error details, types, array order, nulls,
IDs and both timestamps. It ignores object order and JSON whitespace.
Duplicate keys and non-integral numeric representations fail. A mismatch,
missing or extra reply, timeout or failed child exits unsuccessfully.

## Isolation and limits

HTTPX calls FastAPI via ASGI without lifespan startup. A synthetic identity
replaces user lookup while the route guards still run. An audit hook blocks
network connections, binds, DNS queries, subprocesses and SQLite opens
outside the fixture. The collection factory and scheduler are mocks.
Delivery calls fail the replay. Tower runs in process with a caller
extension when signed in. The checker compares Python's observed request
to schedule collection with the Rust `CollectionIntent` response extension.
Only the owner and writer completion probes should request collection.
Neither adapter starts a listener, performs collection or sends messages.

This sequence excludes real authentication, browser cookies, other response
languages, malformed JSON, non-JSON inputs, concurrent writes, storage
faults, background execution and headers besides Content-Type. It checks
the source content above, leaving verification of the installed Python
packages and the rest of the checkout to the runner.
