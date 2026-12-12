# cashpilot-storage-status-api

Use `routes()` with an empty body, no query, and trusted per-request extensions
`Caller { uid: i64, role: String }` and `Fixture(serde_json::Value)`.
Desktop can call `StorageStatus::default().decide(...)` with the same inputs.
One router and its clones represent one synthetic installation. Only a single
boolean persists. Create another router for an independent replay.

| Owner operation | Decision |
| --- | --- |
| GET /api/settings/encryption-key | Derive source, copy state, outside protection and removability. The host may supply public path labels with the typed `DisplayPaths` extension. Without it both values remain null. Only a file source displays the external path. Labels never affect placement decisions. |
| GET /api/settings/earner-secrets | Report worker kind, mode and covered container counts. |
| POST /api/settings/encryption-key/remove-data-copy | Check safety, confirmation, then fresh safety evidence. On success mark the synthetic copy absent and return the new status. |

## Replay

The Tower test applies these steps in order, resolving each named fixture.
Only the host supplies observations. All fixture leaves are booleans.

```json
{
  "fixtures": {
    "only": {
      "storage": {"source_data":true,"data_present":true,"data_readable":true,"data_matches":true}
    },
    "pending": {
      "storage": {"source_file":true,"file_inside":false,"file_matches":true,"data_present":true,"data_readable":true,"data_matches":true}
    },
    "ready": {
      "storage": {"source_file":true,"file_inside":false,"file_matches":true,"data_present":true,"data_readable":true,"data_matches":true},
      "confirmed": true,
      "recheck": {"source_file":true,"file_inside":false,"file_matches":true,"data_present":true,"data_readable":true,"data_matches":true}
    },
    "workers": {
      "workers": [
        {"online":true,"mode_file":true,"containers":[
          {"shaped":true,"catalogued":true,"has_secret":true,"secrets_file":true},
          {"shaped":true,"catalogued":true,"has_secret":true},
          {"shaped":true,"catalogued":true}
        ]},
        {"mode_env":true,"desktop":true,"containers":[{}]},
        {"online":false,"os_android":true}
      ]
    }
  },
  "steps": [
    {"uid":1,"role":"reader","fixture":"ready","method":"POST","path":"/api/settings/encryption-key/remove-data-copy","status":403,"response":{"detail":"Read-only token"}},
    {"uid":1,"role":"owner","fixture":"only","method":"POST","path":"/api/settings/encryption-key/remove-data-copy","status":409,"response":{"detail":"The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted."}},
    {"uid":1,"role":"owner","fixture":"pending","method":"POST","path":"/api/settings/encryption-key/remove-data-copy","status":403,"response":{"detail":{"error":"step_up_required","message":"After this, the data folder alone can no longer decrypt your credentials. Enter your password to delete the copy."}}},
    {"uid":1,"role":"owner","fixture":"workers","method":"GET","path":"/api/settings/earner-secrets","status":200,"response":[
      {"worker_id":1,"worker":"","status":"online","kind":"docker","mode":"file","in_file":1,"in_config":1},
      {"worker_id":2,"worker":"","status":"","kind":"desktop","mode":"env","in_file":null,"in_config":null},
      {"worker_id":3,"worker":"","status":"offline","kind":"android","mode":null,"in_file":0,"in_config":0}
    ]},
    {"uid":1,"role":"owner","fixture":"ready","method":"GET","path":"/api/settings/encryption-key","status":200,"response":{"source":"file","file":null,"file_inside":false,"data_file":null,"data_copy":"same","env_same":false,"outside":false,"removable":true}},
    {"uid":1,"role":"owner","fixture":"ready","method":"POST","path":"/api/settings/encryption-key/remove-data-copy","status":200,"response":{"source":"file","file":null,"file_inside":false,"data_file":null,"data_copy":"none","env_same":false,"outside":true,"removable":false}},
    {"uid":1,"role":"owner","fixture":"ready","method":"GET","path":"/api/settings/encryption-key","status":200,"response":{"source":"file","file":null,"file_inside":false,"data_file":null,"data_copy":"none","env_same":false,"outside":true,"removable":false}},
    {"uid":1,"role":"owner","fixture":"ready","method":"POST","path":"/api/settings/encryption-key/remove-data-copy","status":409,"response":{"detail":"The key file in the data folder is the only copy of a key CashPilotClub needs, so it was not deleted."}}
  ]
}
```

## Observations and limits

- Missing caller returns 401. Non-owners receive 403. Owners can inspect
  metadata at UID zero. Confirmation requires a positive UID. Unsupported
  fields, non-boolean leaves and missing fixtures return 422.
- `storage` requires `data_present` and exactly one true flag among
  `source_data`, `generated` (reported as data), `source_env` and
  `source_file`. A present copy requires both `data_readable` and
  `data_matches` to count as equal. For file sources only an explicit
  `file_inside:false` with `file_matches:true` counts as outside evidence.
  For data sources `env_matches:true` permits the transition. The source
  stays data until the host reports a new source, as in the running server.
- An unsafe initial status returns 409. Missing or false `confirmed` gives
  403 with the public prompt or failure message. `rate_limited:true` gives
  429 for a confirmation attempt. A separate `recheck` must independently
  satisfy the same safety rules for the same source or the result is 409.
  `transition_failed:true` gives a fixed public 500 warning. No failure
  changes state. Stale observations cannot undo success.
- Supply `workers` in server list order. IDs are one-based positions and
  names are blank. `online` maps to online or offline. Omit it for unknown.
  `android` or `os_android` takes priority over `desktop`, then Docker.
  Specify one of `mode_file`, `mode_env`, `mode_unavailable` for a known mode.
  Nonempty `containers` without a `shaped` row yield null counts. Only
  shaped, `catalogued` rows with `has_secret` and neither `custom` nor
  `opted_out` count. `secrets_file` selects the file count. Lists default
  empty. Flags default false unless described above.
- Evidence at c3c833f includes `app/routers/credential_storage.py`,
  `app/database.py`, `app/deps.py`, `app/placement.py`, `app/secret_env.py`,
  `tests/test_encryption_key{,_routes}.py` and `compat/http/routes.jsonl`.
  The host supplies normalized observations. There is no raw input handling,
  authentication, audit storage, rate tracking, external I/O or host action.
