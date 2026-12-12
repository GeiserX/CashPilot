# Settings Tower adapter

Each scenario uses a fresh [server application](../../crates/server-application/README.md)
with the `settings` feature. The group scopes the flat fixture. Axum dispatches
each allowed step by path and method. Steps share in-memory writes and supply
a fresh optional caller with UID 1. Restore and the HTML documentation page
remain restricted to bodyless non-owner probes. OpenAPI, Secure VM self-test
and isolation status accept bodyless owner requests with synthetic observations.
No listener is opened and no worker or host operation runs.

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
