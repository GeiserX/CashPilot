# Asset Tower adapter

This binary dispatches a JSON array of requests through the [shared server
application](../../crates/server-application/README.md) with the `control`
feature. The [asset router](../../crates/assets-api/README.md) receives a
fresh fixture and optional trusted role per request. No listener opens.

From the integrated `rust/` directory, with cached dependencies and the
updated workspace lockfile, run this example for a binary 206, an empty
HEAD 200 and a JSON 404.

```sh
cargo build --offline --locked -p cashpilot-assets-replay
target/debug/cashpilot-assets-replay <<'JSON'
[
  {"method":"GET","path":"/static/logo.png","headers":{"range":"bytes=1-2"},
   "fixture":{"assets":{"logo.png":[137,255,0,42]}}},
  {"method":"HEAD","path":"/i18n/en.js?v=v9.8.7",
   "fixture":{"version":"9.8.7","catalogs":{"en":{"hello":"Hello"}}}},
  {"method":"GET","path":"/docs","role":"owner","fixture":{}}
]
JSON
```

The shared application needs the checkout's services and language files at
router construction. Locale probes require explicit synthetic catalogs.
The allowed request headers are `accept-encoding`, `range`, `if-range`,
`if-none-match` and `if-modified-since`, spelled in lowercase. Requests
default to identity encoding.

Each ordered reply is `[status, content_type, raw_bytes, headers]`.
The media type can be null. Each byte is an integer from 0 to 255, including
for compressed responses. The [HTTP checker](../../compat/assets-http/README.md)
describes the selected response headers and runs the two implementations.
