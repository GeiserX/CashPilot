# cashpilot-import-api

In-process Axum replay for synthetic fixtures only. Each call to `routes()`
creates a disposable store. Router clones share writes. Inject trusted
`Extension(Caller { uid, role })` and optional `Extension(Fixture(json))`
per request. Missing callers get 401. Reader and fleet get 403. Only the
owner may write or use import routes. Viewer and writer can list masked
custom services. `src/catalog.json` stays at the pinned 3.x catalog that the
replay is compared with, so a service that ended later is still active there.
The shipped server does not read it. The pure `custom::Definition`, `custom::Services` and
`imports::Drafts` APIs also work without HTTP.

| Route | Behavior |
| --- | --- |
| GET, POST /api/custom-services | Sorted catalog views and validated creation |
| PUT, DELETE /api/custom-services/{slug} | Fixed slug on edit, deployment guards and tombstones |
| POST /api/import/preview | Detect source, map aliases, calculate field states, collector and deployment visibility |
| POST /api/import/apply | Recompute selected rows, validate before writes, record draft and collector key names |
| GET /api/import/drafts | Sorted draft metadata and key names |
| DELETE /api/import/drafts/{slug} | Forget without clearing configured keys |
| POST /api/import/drafts/{slug}/deploy | Validate draft and worker choice, project an observed dry run only |

## Synthetic input

The following fixture supplies an observation for the preview request
`{"files":[{"name":"sample","content":"one"}]}`. Add
`"slugs":["honeygain"]` to apply. File content is an opaque fixture ID.
Unknown IDs are refused. Object-shaped uploads get a JSON syntax check
without decoding settings. Only the fixture supplies observed fields.

```json
{
  "import_files": {
    "one": {"apps":{"honeygain":{"enabled":true,"email":"sample@example.test","password":{"is_set":true}}}},
    "two": {"env":{"REPOCKET_API":{"is_set":true},"USE_PROXIES":"true"}}
  },
  "imported_at":"2026-01-01 08:30:00",
  "configured_keys":["bitping_email"],
  "deployments":[{"slug":"honeygain","status":"external"}]
}
```

- Use money4band `apps` and optional top-level setting names in `settings[]`,
  or `env` with source-specific aliases. Use synthetic public strings, presence
  flags `{"is_set":true}`, `{"retype":true}` or `{"invalid":true}`. Only public
  fields accept typed `extra[slug][key]` overrides. Never supply credentials.
- Optional `import_drafts[]` seeds contain slug, source, imported_at and keys.
  Writes override seeds. New timestamps default to the UTC epoch string.
  `ephemeral_key: true` models a refusal and `fail_save` names a failing slug.
- `custom_services` maps slugs to name, image and optional command, data_path,
  mem_limit and env entries with key, secret, is_set and public value. Commands
  are inert owner display text. `custom_service_tombstones[]` and
  `custom_deploying[]` hold slugs. Visibility uses `containers[]` (slug, _node),
  `placements[]` (slug, worker_id), `workers[]` (id, name), `worker_specs[]`
  (slug, worker_id, spec.instances) and `deployments[]` (slug, status).
- For automatic worker choice supply status, can_command and desktop on workers.
  An explicit `worker_id` skips selection. A matching `deploy_observations[]`
  entry with slug, worker_id and synthetic container_id produces the basic
  success shape with `x-cashpilot-dry-run: true`. Otherwise an eligible target
  returns 501. This has no side effects.

## Evidence and limits

Pinned to server c3c833f, compat/http/routes.jsonl, app/main.py,
app/custom_services.py, app/database.py, app/routers/importers.py and
app/importers/parse.py. The embedded JSON includes source mappings and
stop notices from app/importers/sources.yml, file errors from app/i18n/en.json
and display, eligibility and field metadata for the referenced services.
All instructions in notices are display text only. Tower cases follow
tests/test_custom_services.py and tests/test_importers_routes.py.

English errors only. Invalid worker IDs include the public query value.
Missing custom fields report an empty input object to keep settings private.
Some model types are stricter. No settings parser, secret storage,
encryption, identity or password checks, worker transport, full deploy
policy, device linking, deployment or collector writes.
