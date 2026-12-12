# Offline asset HTTP replay

Use a disposable Linux runner with the integrated workspace lockfile, cached
Rust dependencies and Python 3.13 provisioned from the pinned server lockfile.
Keep the candidate's `services/` and `app/i18n/` beside `rust/` for the shared
router. Run from `rust/` with the trusted server export in `../../server`.

```sh
cargo test --locked --offline -p cashpilot-assets-replay
cargo build --locked --offline -p cashpilot-assets-replay
../../server/.venv/bin/python -IB compat/assets-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-assets-replay
```

The binary path shown is the default. Use `--group static`, `--group i18n`
or `--group disabled-docs` to select a subset.

## Coverage

[cases.py](cases.py) defines 59 requests. The counts describe fixtures.
Run the comparison to obtain pass counts.

| Inventory operation | Inputs | Cases |
| --- | ---: | --- |
| GET /static/{path:path} | 16 | CSS, binary PNG bytes, percent-encoded path, release queries, validators, ranges, 416, missing file and gzip threshold |
| HEAD /static/{path:path} | 10 | Full and partial representations, dates, weak validators, 304 and missing file |
| GET /i18n/{locale}.js | 13 | Ordered English, Spanish translations and stale or empty fallback, Arabic direction, gzip, validators, versioning and unavailable locales |
| HEAD /i18n/{locale}.js | 12 | Available and unavailable locales, weak and exact validators, release and development queries |

Eight additional 404s cover GET and HEAD on `/i18n/unknown.txt` and GET on
`/docs` and `/openapi.json` as anonymous, viewer and owner. The
[shared checker](../server-http/check.py) excludes those paths from operation
counts. These asset mounts are public. Their negative states include missing
files, unsupported or absent locales and unsatisfiable ranges. There are no
role-based 401 or 403 responses on the mounts.

For each inventory operation, `success=1` requires a matched 2xx case.
`full=1` also requires every recorded case for the operation to match.
A mismatch exits nonzero and identifies the request and differing header
or byte offset.

## How the comparison works

[check.py](check.py) uses the shared source manifest to verify CashPilot
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf` before importing the app.
It stages only synthetic files and catalogs in a temporary directory.
Static ETags and modification dates are input metadata derived from the
staged file stats with Starlette before dispatch. The [Tower adapter](../../apps/assets-replay/README.md)
receives the file contents, metadata, catalogs and version as applicable.
Each router chooses the media type, status, headers and body.

[reference.py](reference.py) rebuilds the fixed requests in an isolated
child, redirects the pinned static and translation roots, and uses HTTPX
ASGI transport against the application without lifespan or redirects.
The [control isolation helper](../control-http/reference.py) blocks network
access, child processes, disk databases and file writes during replay.

Each side must return the expected status and complete Content-Type,
including charset or absence. The checker compares raw body bytes even for
JSON errors, and requires empty HEAD, 304 and 416 bodies. It compares ETag,
Last-Modified, Cache-Control, Accept-Ranges, Content-Range, Content-Encoding,
Vary and Content-Length. A 304 permits either omitted or zero length.
For gzip it checks each compressed length against its own stream and compares
the decompressed bytes. Gzip wire identity, multipart ranges, mount redirects,
global middleware headers and authentication are outside this replay.
The [control replay](../control-http/README.md) separately covers shipped files.
