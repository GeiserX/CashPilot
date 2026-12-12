# Control Tower adapter

Each case uses a fresh [server application](../../crates/server-application/README.md)
with the `control` feature. The required group names the flat fixture. Axum
matches the path and method. The optional role supplies a request-local caller
with UID 1. Raw body text, byte ranges and HEAD requests pass through unchanged.
No listener is opened.

These cases read a public fixture range (206) and exercise a denied read (403).

```json
[
  {"group":"assets","method":"GET","path":"/static/demo.txt","byte_range":"bytes=0-2","fixture":{"assets":{"demo.txt":"sample"}}},
  {"group":"import","method":"GET","path":"/api/import/drafts","role":"writer"}
]
```

See [control HTTP replay](../../compat/control-http/README.md) for the command,
reference probes, response triples and coverage limits.
