# Synthetic isolation observations

The six handlers use only `Fixture["isolation"]` for external observations. The central router supplies authorization. Request fields cannot set an observation. Omit an unavailable inventory or check result to obtain HTTP 503. Use only synthetic, display-safe strings.

| Route | Fields under `isolation` | Behavior |
| --- | --- | --- |
| GET `/api/runtimes` | `runtimes` is a string array. `default_runtime` is an optional string. | Sorted unique names, including an explicitly empty list. Empty or absent default becomes null. |
| POST `/api/secure-vm/selftest` | `selftest` holds booleans `confirmed_worker`, `secure_vm`, `accepted` and optional `strerror`. | Requires all three in order. A missing or negative decision yields 401, 404 or 503 respectively. |
| POST `/api/isolation-check` | `check` holds optional `busy`, `mode`, `reason`, `complete` and an array `findings`. Each finding needs strings `kind`, `detail`, `docs` and boolean `exposure`. | Busy yields 409. Any exposure takes priority. A clean report requires explicit completion and no reason. Unobserved report sections keep their initial empty or null values. |
| POST `/api/layers/gvisor-check` | `gvisor` holds optional `busy`, `network`, `checked_at` and an array `observations`. Each row has a `name`, boolean `kernel` and `dns`, optional `kernel_why` and `dns_why`, or an `error`. | Busy yields 409. Empty means not installed. Green requires both positive observations for every row. Missing timestamps use the Unix epoch. |
| POST `/api/isolation` | `enable` holds optional `conflict` or `runtime_error` strings, boolean `applied`, `outside` array of objects with string `name` and boolean `running`, optional `backend` and numeric `applied_at`. | The request must supply literal `{"enable":true}`. Conflict and runtime failures yield 409. Success requires an applied observation and an explicit outside inventory. |
| POST `/api/proxy-test` | `proxy_test.outcome` is `invalid`, `non_public`, `failed` or `distinct_public`. Optional `country` and unsigned integer `ms` describe the sample. | These outcomes map to 400, 409, 500 and 200. Unknown outcomes yield 503. Success uses the fixed exit sample from the Python endpoint test. |

Proxy requests need a `proxy` object containing a string `kind`. Other fields are skipped. All semantic validation, proxy operation outcomes and exit eligibility are synthetic. The error set covers representative outcomes and omits provider-specific variants. The checks summarize supplied observations without collecting evidence, storing state, or running any host operations.
