# Synthetic supporter preference

Use `cashpilot_supporter_api::routes()` in process with Tower. The trusted
host injects `Caller { uid: i64, role: String }` and optional `Fixture(Value)`
as request extensions. The three operations on `/api/supporter-key` check
for an owner before decoding input. Missing callers get 401. Reader, fleet,
writer, viewer and unknown roles get 403 with the source's English detail.

| Method | Request | HTTP 200 result |
| --- | --- | --- |
| GET | Empty body | Current public About view |
| PUT | `{"save":true}` or `{"key":true}` and a verified candidate in this request's fixture | Replaced view |
| DELETE | Empty body | Empty view, including on repeated removal |

The fixture is an object with optional `initial` and `candidate` observations.
Each has a required boolean `verified`, optional nullable string `name` and
a string `issued` in YYYY-MM-DD form for verified observations. A missing
`initial` means empty. An initial `{"verified":false}` means stored and
removable, with `supporter:false` and null name and date. The first successful
operation initializes one installation-wide view shared by router clones.
Later fixtures cannot reset it. A fresh router starts a separate replay.

PUT takes only a synthetic save intent. The metadata differential uses the
source field name `key` as a boolean alias for `save`. Strings, both fields
together and duplicate fields are rejected. Unknown fields, invalid input, bodies
over 1024 bytes and missing or unverified PUT candidates give 400 without
changing state. Only host observations supply profile fields. Names lose
control and format characters, collapse whitespace and stop at 64 Unicode
code points. Blank names become null. Desktop code can use
`Observation::stored_view`, `Observation::save_view` and `View::default()`.

## Replay examples

Inject the caller and fixture separately and send only the body over Tower.

```json
{
  "caller": {"uid": 1, "role": "owner"},
  "fixture": {"candidate": {"verified": true, "issued": "2024-02-29", "name": " Demo   A "}},
  "method": "PUT",
  "path": "/api/supporter-key",
  "body": {"save": true},
  "expected": {"status": 200, "body": {"supporter": true, "name": "Demo A", "issued": "2024-02-29", "stored": true}}
}
```

```json
{
  "caller": {"uid": 1, "role": "writer"},
  "fixture": {"candidate": {"verified": true, "issued": "2024-02-29"}},
  "method": "PUT",
  "path": "/api/supporter-key",
  "body": {"save": true},
  "expected": {"status": 403, "body": {"detail": "Owner access required"}}
}
```

## Evidence and limits

CashPilot server revision `c3c833f` registers the router in `app/main.py`.
See `app/routers/supporter.py` for method order and responses,
`app/deps.py` for owner checks, `app/i18n/en.json` for details,
`app/supporter_key.py` for the public view and name rules, and
`rust/apps/server/tests/s1_mounts_parity.rs` for behavioral cases.
The three method entries in `compat/http/routes.jsonl` identify the route
and leave response fields opaque.

This adapter covers public display state only. It excludes the original PUT
payload, credential processing, verification, persistence, audit events,
localization and external I/O. The injected result has no effect outside
this synthetic router. Use a fresh replay to model a changed verification
result for a stored preference.
