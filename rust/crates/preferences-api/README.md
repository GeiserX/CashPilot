# CashPilot user preferences

This crate implements three in-process Axum routes and a synchronous SQLite
store for disposable synthetic fixtures. It follows CashPilot `c3c833f4`.

## Fixture contract

Use `cashpilot_store_server::migrate(path, CredentialMigration::SkipForCompatibility)`
on a fresh temporary file. Open it with rusqlite, enable foreign keys on that
connection and seed synthetic user IDs as in [the tests](tests/routes.rs).
Pass the idle connection in autocommit mode to
`cashpilot_preferences_api::routes(connection: rusqlite::Connection) -> axum::Router`.

Router clones share one connection. Inject a trusted caller into each request
or apply a layer to a clone before calling Tower's `oneshot`.

```rust,ignore
use axum::Extension;
use cashpilot_preferences_api::{Caller, CollectionIntent, routes};
use tower::ServiceExt;

let app = routes(connection);
let caller = Caller { uid: 7, role: "writer".into() };
let response = app.clone().layer(Extension(caller)).oneshot(request).await?;
let intent = response.extensions().get::<CollectionIntent>().copied();
```

An absent caller gets 401. The `reader` and `fleet` roles get 403. UID 0
can read but receives 400 on a valid preferences save. Only the trusted
host determines identity and role. No headers or body fields supply either.

| Operation | Behavior | Pinned source |
| --- | --- | --- |
| GET /api/mode | Always returns `{"docker":false,"mode":"ui"}` after the caller check | app/main.py, api_mode |
| GET /api/preferences | Six defaults with a boolean setup flag for a missing row. Stored rows have an integer flag, user_id, created_at and updated_at as well as the five other preferences | app/main.py, api_get_preferences |
| POST /api/preferences | Validates the optional fields, saves once and returns `{"status":"saved"}` | app/main.py, PreferencesUpdate and api_set_preferences |

A successful POST explicitly setting setup_completed to true attaches
`CollectionIntent { uid: i64 }` to the response extensions for an owner or
writer, even on repeated completion. Viewers can complete setup. The intent
is observable only in process. The crate starts no work and sends no events.

## Shared store

`Store::new(&connection)` borrows the migrated connection. Its methods mirror
the three user preference helpers in app/database.py.

- `get(uid)` returns `rusqlite::Result<Option<Preferences>>`. The router supplies
  defaults on a miss without inserting a row.
- `save(uid, &PreferencesUpdate)` returns `rusqlite::Result<()>`. One upsert
  merges changes. Omitted and null fields preserve stored values. Empty
  strings are valid for timezone and selected_categories. Both are opaque
  strings. The language value `auto` clears the choice. An empty JSON object
  still inserts defaults or refreshes updated_at.
- `mark_setup_completed(uid)` returns `rusqlite::Result<()>` and updates
  existing rows only. The store performs no role or picker validation.

The router follows app/deps.py and app/auth.py for role checks, app/themes.json
for the five theme IDs, and app/i18n/en.json for English errors. The shared
cashpilot-i18n picker order matches all 20 installed catalogs at this revision.
Unknown fields are ignored. Invalid field types produce 422 details in model
order. Invalid mode, theme or language choices produce 400 before any write.

## Limits

- Small trusted fixtures only. The router buffers the request body and
  serializes blocking SQLite calls under a mutex. The host handles migration,
  foreign keys and synthetic user creation. Database failures return a
  generic 500. SQLite supplies UTC timestamps at second resolution.
- English only. No catalog discovery, locale negotiation, authentication,
  production middleware, listener, network calls, scheduling or collection.
- Use JSON with an explicit application/json content type for replay.
  Missing Content-Type also selects JSON here. Caller checks precede
  decoding. Malformed JSON diagnostics use serde_json byte offsets and
  messages. Nonstandard numbers, extreme numeric inputs and invalid Unicode
  can differ from Python. Single trailing slashes redirect to relative URLs.
