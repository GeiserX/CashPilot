# Settings Tower adapter

Each scenario uses a fresh [server application](../../crates/server-application/README.md)
with the `settings` feature. The group scopes the flat fixture. Axum dispatches
each allowed step by path and method. Steps share in-memory writes and supply
a fresh optional caller with UID 1. The HTML documentation page remains
restricted to bodyless non-owner probes. OpenAPI, Secure VM self-test
and isolation status accept bodyless owner requests with synthetic observations.
No listener is opened and no worker or host operation runs.

Owner restore previews require a `restore` fixture with `simulation: true`,
public `upload` metadata and optional `workers` and `ledger` observations.
The upload body must be empty. The selection accepts only
`{"upload_id":"simulation-1","worker_id":7}` with an integer worker ID.
The adapter excludes confirmation outcomes and worker receipts. Non-owner
probes remain bodyless.

For empty service observations the adapter accepts only the fixture below.
The field name declares a known service with no stored settings. Steps in
that scenario are limited to bodyless health reads and DELETE requests for
`sample` or `missing`. The following requests expect an empty array (200),
a clear acknowledgement (200) and an unknown service error (404).

```json
[{"group":"service-settings","fixture":{"services":[{"slug":"sample","fields":[{"name":"slot"}]}]},"steps":[
  {"method":"GET","path":"/api/credentials/health","role":"viewer"},
  {"method":"DELETE","path":"/api/config/sample","role":"owner"},
  {"method":"DELETE","path":"/api/config/missing","role":"owner"}
]}]
```

These steps change the public currency (200), deny a viewer (403) and
read the saved value as the owner (200).

```json
[{"group":"service-settings","fixture":{"config":{"power_currency":"EUR"}},"steps":[
  {"method":"POST","path":"/api/config","role":"owner","body":{"data":{"power_currency":"USD"}}},
  {"method":"GET","path":"/api/config","role":"viewer"},
  {"method":"GET","path":"/api/config","role":"owner"}
]}]
```

The schema fixture contains the document before hidden routes are removed.
The worker fixture records a previously observed acknowledgement and an
empty isolation inventory. Each owner request below expects 200. The viewer
request expects 403.

```json
[
  {"group":"api-docs","fixture":{"schema":{
    "openapi":"3.1.0","info":{"title":"Sample","version":"1"},
    "paths":{"/api/docs":{"get":{}},"/api/openapi.json":{"get":{}}}
  }},"steps":[{"method":"GET","path":"/api/openapi.json","role":"owner"}]},
  {"group":"worker-health","fixture":{"workers":[{
    "id":7,"status":"online","has_url":true,"isolation":{
      "selftest":{"confirmed_worker":true,"secure_vm":true,"accepted":true},
      "enable":{"applied":true,"backend":"nft","applied_at":1700000000.25,"outside":[]}
    }
  }]},"steps":[
    {"method":"POST","path":"/api/workers/7/secure-vm/selftest","role":"owner"},
    {"method":"POST","path":"/api/workers/7/isolation","role":"owner"},
    {"method":"POST","path":"/api/workers/7/isolation","role":"viewer"}
  ]}
]
```

See [settings HTTP replay](../../compat/settings-http/README.md) for the command,
reference probes, response triples and coverage limits.
