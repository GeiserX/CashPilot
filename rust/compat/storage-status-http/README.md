# Storage status HTTP replay

Run from `rust/` on a disposable offline Linux runner with cached dependencies,
the integrated workspace lockfile, and a trusted CashPilot export at
`../../server` with its locked Python 3.13 environment.

```sh
cargo build --offline --locked -p cashpilot-storage-status-replay
../../server/.venv/bin/python -IB compat/storage-status-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-storage-status-replay
```

The default suite runs all 23 requests. Both adapters receive the same
synthetic display paths. They never read a file at either location.

| GET operation | Ready | All | Owner cases |
| --- | ---: | ---: | --- |
| `/api/settings/earner-secrets` | 8 | 8 | Empty list and two ordered inventories. Includes Android by either field, desktop, Docker, all modes and unknown mode, absent shapes, file and config counts, and exclusions. |
| `/api/settings/encryption-key` | 15 | 15 | Ten cases spanning data, generated, environment and file sources, copy states, equality and placement. |

Both rows include the [control role fixtures](../control-http/cases.py) for
anonymous (401), fleet, reader, viewer and writer (403). The pinned Python
status calculation always emits a string for `data_file`. For a file source
it also emits a string for `file`. The Rust host supplies those strings through a typed extension.
The labels are separate from the boolean observations and cannot influence
the decision. The replay compares both path fields including nulls.

[check.py](check.py) uses the [server comparator](../server-http/check.py)
to check the expected HTTP status, exact `application/json` content type
and entire decoded JSON body. Object order and numeric spelling may differ.
Array order, types, missing fields and nulls matter. Duplicate keys and
non-finite numbers fail. A mismatch reports the request on stderr and
produces a nonzero exit. One line per operation on stdout follows
[the coverage format](../coverage/report.py). Success requires a fully
matched 2xx response. Full coverage also requires every recorded case to
be selected and matched.

## Boundaries

[reference.py](reference.py) verifies SHA-256 digests of the seven source
and translation files it uses from `c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`.
It compiles only named definitions, including the original GET decorators,
owner guards, worker classification and coverage functions. It never imports
the server application. HTTPX calls FastAPI in process without lifespan,
redirects or a listener. The metadata replay's audit hook blocks connections,
database opens, writes and subprocesses in the reference.

The [Tower adapter](../../apps/storage-status-replay/src/main.rs) runs the
existing router in process. It reads a JSON array of `{path, role, fixture}`
probes from stdin and returns ordered `[status, content_type, body_text]`
triples. Every request is a bodyless GET on one of the two literal paths.
A null role omits the caller. Other roles use UID 1.

[Cases](cases.py) supply only boolean observation leaves. Python uses
in-memory worker rows, catalog field metadata without values, pure synthetic
paths and boolean equality operands. Caller lookup and the owner role
predicate use fixtures. No real authentication, keys, credentials, settings,
worker contact, filesystem probes or changes to storage are exercised.
