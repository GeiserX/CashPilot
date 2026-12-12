# Protected policy API

**Denials only. No success-path parity.** The host supplies trusted per-request
`Extension(Caller { uid, role })` and optional `Extension(Fixture(json))`.
`routes()` wraps the pure `decide` function. Every completed gate ends in HTTP
501 with `{"detail":"Protected operation unsupported: provider not linked"}`.
There is no protected provider, success payload or action. Missing callers
receive 401. Only owners reach the remaining checks. Reader and fleet roles
retain their specific 403 messages.

| Server index | Route | Negative checks after owner check |
| --- | --- | --- |
| 57 | POST `/api/services/{slug}/test-credentials` | Unknown public service |
| 73 | POST `/api/payout-registry/{slug}/backup-export` | Object shape, selection, confirmation, critical state, worker placement and feature |
| 108 | POST `/api/fleet/api-key/reveal` | Unsupported immediately |
| 116 | POST `/api/identities/export` | Positive owner ID, consent |
| 117 | POST `/api/identities/{identity_id}/reveal` | Positive owner ID, numeric ID, metadata presence |
| 118 | POST `/api/services/{slug}/wallet-seed/reveal` | Positive owner ID, query and body shape, service and worker feature, recent count, consent |
| 131 | GET `/api/workers/{worker_id}/secure-vm/commands` | Numeric ID, host eligibility, duplicate label, UI classification |
| 167 | POST `/api/settings/encryption-key/reveal` | Consent prompt, zero-ID refusal, consent result |

## Synthetic observations

Request bodies and UI addresses are never read. Inject synthetic facts only.
An absent fixture represents empty metadata. Invalid fixtures and unknown
fields fail closed with 501 after caller and path/query checks. Booleans default
to false, counts to zero, lists to empty, and optional fields to absent.

- `public_slug` is a synthetic public display slug. A matching fixture is
  required before a slug can appear in an error. `known_service`,
  `critical_state` and `wallet_supported` describe that service.
  `identity_ids` lists numeric IDs with available records.
- `body_object` and `invalid_types` classify the input. For backup,
  `option_count`, `confirmation_required`, `confirmation_matches` and optional
  numeric `worker_id` describe the selection. Omit missing or invalid IDs.
- `step_up` is one of `missing` (default), `failed`, `limited`, `confirmed`.
  `recent_reveals` counts events within the preceding hour. Five triggers 429.
- Each entry in `workers` requires integer `id` and `kind` from `host`,
  `desktop`, `android`, `vm`. Optional numeric `label` renders as “Box N”.
  Flags are `receiving`, `runs_service`, `state_backup`, `wallet_feature`
  and `has_vm`. The wallet query may select an explicit `worker_id`.
  `ui` is `invalid` (default), `ipv6`, `public_http` or `eligible`.

For POST `/api/identities/export` with synthetic owner UID 1, inject each
fixture separately. The first returns 403 with `step_up_required`. The
second clears the consent gate and still returns 501.

```json
{"step_up":"missing"}
```

```json
{"step_up":"confirmed"}
```

For POST `/api/services/demo/wallet-seed/reveal` with the same caller, this
fixture returns 429 before consent.

```json
{"public_slug":"demo","body_object":true,"wallet_supported":true,"recent_reveals":5,"workers":[{"id":7,"kind":"host","receiving":true,"wallet_feature":true}]}
```

## Evidence and limits

The server-only indices come from `compat/http/routes.jsonl`. Rules and English
messages follow server c3c833f, `app/main.py`, `app/deps.py`,
`app/routers/credential_storage.py`, `app/routers/secure_vm.py` and
`app/i18n/en.json`. The negative Tower cases in `tests/denials.rs` cover
all routes and check the single-field error envelope. Authorization precedes
validation in this adapter. Validation errors omit submitted input.
Body shape, consent, capabilities and counts are observations. No live
verification, session handling, rate tracking, audit writes, provider errors,
credential testing, key or seed handling, exports or VM commands are implemented.
