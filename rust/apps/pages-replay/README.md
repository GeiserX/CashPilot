# Pages Tower replay

This offline adapter sends each input to a fresh
[cashpilot-pages-api](../../crates/pages-api/README.md) router through Tower.
It accepts only GET requests for the paths in `Page::ALL`. It supplies a
synthetic caller with UID 1, passes the language header and optional fixture
to the router, and never opens a listener or follows a redirect.

Input is a JSON array on stdin. For example,

```json
[
  {"method":"GET","path":"/settings","role":"viewer","accept_language":"es"},
  {"method":"GET","path":"/import","role":"owner","accept_language":"en","fixture":{"base_path":"/demo"}},
  {"method":"GET","path":"/fleet","role":"reader","accept_language":"fr","fixture":{"preferences":{"language":"ar","theme":"sunrise"}}},
  {"method":"GET","path":"/onboarding","role":"owner","accept_language":"en","fixture":{"has_any_users":false}}
]
```

The optional `fixture.screen` object passes through to the renderer for
synthetic panel data. The comparison uses the default screens. Supply only
trusted, public fixture facts. There is no input for arbitrary headers,
credentials or request bodies.

Stdout contains one ordered JSON array of
`[status, content_type, location, cache_control, body_text]` rows.
Missing headers are null. The body is the complete UTF-8 response, including
the empty string for redirects. The [page checker](../../compat/pages-http/README.md)
counts complete redirect and denial matches separately from partial DOM checks.
