# Settings Tower adapter

Each scenario uses a fresh [server application](../../crates/server-application/README.md)
with the `settings` feature. The group scopes the flat fixture. Axum dispatches
each allowed step by path and method. Steps share in-memory writes and supply
a fresh optional caller with UID 1. Restore, documentation, secure VM self-test
and isolation changes remain restricted to bodyless non-owner probes.
No listener is opened.

These steps change the public currency (200), deny a viewer (403) and
read the saved value as the owner (200).

```json
[{"group":"service-settings","fixture":{"config":{"power_currency":"EUR"}},"steps":[
  {"method":"POST","path":"/api/config","role":"owner","body":{"data":{"power_currency":"USD"}}},
  {"method":"GET","path":"/api/config","role":"viewer"},
  {"method":"GET","path":"/api/config","role":"owner"}
]}]
```

See [settings HTTP replay](../../compat/settings-http/README.md) for the command,
reference probes, response triples and coverage limits.
