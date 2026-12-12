# Offline page comparison

Run from the integrated candidate's `rust/` directory with a prepared
lockfile, stable Rust and cached dependencies. Use a trusted, read-only
CashPilot export at `../../server`, pinned to
`c3c833f44ac80b9286c31cd9650ce6cd307e5ebf`, and its Python 3.13 environment.
The candidate needs `services/`, `app/i18n/` and `app/themes.json` at the
build checkout or in the sibling server export used by the catalog loader.

```sh
cargo build --locked --offline -p cashpilot-pages-replay
../../server/.venv/bin/python -IB compat/pages-http/check.py \
  --source ../../server --candidate target/debug/cashpilot-pages-replay
```

The default `--suite all` runs both groups. Select `--suite exact` or
`--suite dom` to run one. A mismatch exits nonzero and identifies the
case number, group, role, path and difference. Counts below describe
the fixed inputs. No execution result is implied.

| GET routes | Exact HTTP cases | Partial DOM cases |
| --- | ---: | ---: |
| `/`, `/setup`, `/catalog`, `/fleet` | 0 | 21 |
| `/settings`, `/activity`, `/payouts` | 12 | 6 |
| `/import` | 6 | 0 |
| `/onboarding` | 2 | 2 |
| Total | 20 | 29 |

**Exact HTTP** compares status, Content-Type, Location, Cache-Control and
the entire UTF-8 body. Sixteen owner-only denials require HTTP 403 and
the same JSON text, including the localized detail. Writer, viewer, reader
and uppercase `OWNER` exercise all four restricted routes. The reference
must reject before reading saved preferences. Owner import redirects use
307, `no-store` and `/settings#set-import`. Onboarding with existing users
returns 303 to `/login`. Both redirects require an empty body and run at
the root and under `/demo`.

**Partial DOM** checks HTTP 200 and HTML media, absence of redirect and
cache headers, the first h1, language, direction and theme. It checks the
ordered top navigation destinations and active state, owner Settings link,
separate owner Setup action, non-owner Setup tab and role badge. Settings
must expose the import target and its localized heading. The standalone
onboarding page uses the first welcome heading and ignores saved preferences.
Heading comparisons decode HTML entities and collapse whitespace.

These 29 cases receive **zero full HTML response credit**. The checker
emits separate totals and never submits partial results to the HTTP route
coverage counter. It excludes screen content beyond those elements, provider
ranking, scripts, styles, browser behavior and headers outside the five-field
[replay protocol](../../apps/pages-replay/README.md).

## Isolation

The parent verifies the server HTTP source manifest plus SHA-256 hashes
covering templates, themes and language files. The ASGI child regenerates
only the fixed cases. It reuses the control HTTP isolation hook and runs
the pinned app without lifespan startup, in a disposable environment with
network, file writes, disk databases and subprocesses blocked. The reference
supplies synthetic caller, mount, user-existence and preference facts, a
disabled fleet identity and an inert background locale. No database is
initialized. A fresh HTTPX client per case discards language cookies.

Use an offline runner without secrets. These checks exercise page policy
after caller selection. They exclude authentication, sessions, anonymous
routing, proxy trust and all access-pages endpoints. The login location
is compared as text only. Neither client follows redirects.
