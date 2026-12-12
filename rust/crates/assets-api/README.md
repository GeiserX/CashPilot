# cashpilot-assets-api

In-process Axum router for CashPilot server c3c833f4. Static assets and language
bundles are public on the sign-in page. The host can supply a trusted Caller,
but these URLs ignore identity.

| Methods | URL | Result |
| --- | --- | --- |
| GET, HEAD | /static/{path:path} | Fixture bytes, file validators and single byte ranges |
| GET, HEAD | /i18n/{locale}.js | Ordered window.CP_I18N script, SHA-256 ETag or plain 404 |
| GET | /docs, /openapi.json | FastAPI JSON 404 even for owners |

## Fixture

Pass an optional Extension(Fixture(value)) per request. For example,

~~~json
{
  "version": "9.8.7",
  "assets": {
    "js/app.js": {
      "body": "let ready = true;",
      "content_type": "text/javascript; charset=utf-8",
      "etag": "\"fixture\"",
      "last_modified": "Wed, 21 Oct 2015 07:28:00 GMT"
    },
    "img/example.png": [137, 80, 78, 71]
  },
  "catalogs": {
    "en": {"activity.asn.download": "Download now"},
    "es": {"activity.asn.download": {"text": "Descargar ahora", "source": "003977f0b57d"}}
  }
}
~~~

The router reads relative keys from the immutable assets map. Values may be
UTF-8 strings, byte arrays or objects with a body and optional metadata.
Missing assets return 404. No request or fixture names a host file. Default
metadata uses the extension, a quoted content digest and the Unix epoch.
Supply the observed ETag and HTTP date to reproduce filesystem validators.

Without catalogs the router snapshots the checkout's app/i18n JSON files once,
using only the shared language registry. It supports rust/ inside the server
checkout or a server/ checkout beside the Rust workspace's parent. A fixture
catalogs object replaces that snapshot. English defines message keys and order.
The pure bundle_js and versioned functions can also be called without HTTP.

A matching displayed release in any v query field enables one year of immutable
caching. The default version is dev. Static 304s keep the ETag, while bundle
304s also keep Cache-Control. Gzip starts at 1024 bytes.

## Evidence and limits

See compat/http/routes.jsonl, app/main.py, app/version.py, app/i18n/__init__.py,
tests/test_static_assets_are_versioned.py, tests/test_i18n.py and
tests/test_beads_batch_1.py. Tower tests include English, Spanish and Arabic
bundle lengths and ETags from the pinned checkout. The Linux comparison
loads all three catalogs from the same reference as the expected bytes.
Workspace tests independently check the current English text, message order
in all three scripts and each ETag against its actual body. Fixture tests cover stale
translations, HTML, query decoding, conditional GET and HEAD, gzip and 404s.

This crate excludes global middleware, redirects at bare mount points, multipart
byte ranges, the owner-only /api docs and the worker's separate documentation.
Compression is checked by decoded content. Compressed wire bytes can vary.
