# cashpilot-preferences-ui

Two read-only Leptos screens for a host that already has authorized CashPilot
data. Include `CSS` once in the shell. Each call to `screen` returns one
`main` landmark with its own page heading, language and text direction.

| Call | Input |
| --- | --- |
| `screen(&data, &messages, false)` | The JSON response from `GET /api/preferences` |
| `screen(&data, &messages, true)` | The JSON response from `GET /api/earnings/payouts` |

[The synthetic fixture](fixtures/screens.json) bundles both bodies under
`preferences` and `payouts`. You can pass the bundle to either call. The host
provides a `cashpilot_i18n::Catalog` built from the existing app catalogs. If
the host bundles a subset, include the message keys in [the view](src/lib.rs)
plus `i18n.list_and` and `i18n.list_sep` for category lists.
For keys the host omits, [the English fallback](src/en.json) is an exact
subset of CashPilot `c3c833f4` app messages. The tests check that subset
against the source catalog.

## Display rules

- Settings show the saved language, theme, time zone, setup mode, completion
  status and categories. Null language and theme mean automatic and default.
  The saved language is displayed in its native spelling. The host's locale
  still controls all labels. Theme and setup mode use their API identifiers.
- Completion accepts the initial boolean or a stored 0 or 1. The wizard saves
  category IDs as a JSON array inside a string. An empty array means none
  selected. Unrecognized IDs and malformed values display as unknown.
- Recorded payouts and payout questions keep their own API order and counts.
  A missing list shows the load failure message. An empty list shows zero.
  Each row shows the service, optional method, original calendar day from
  `detected_at` and native amount. The day stays fixed across time zones,
  including for manual entries confirmed on a later day.
- Zero, small fractional amounts and unknown values remain distinct. The
  view never supplies a default currency, computes a USD equivalent or adds
  amounts across currencies. It ignores IDs, account metadata and extra fields.
  Supply public display text only, including in the free-form method field.

The crate performs no I/O, holds no account state and offers no actions. The
host owns authorization, sanitizing its input records and choosing one
Leptos rendering mode. Default features select SSR. For a WASM client,
disable defaults and enable `csr`. Calendar validation uses Chrono without
its clock feature.

## Verification

From the Rust workspace in a full CashPilot checkout, run
`cargo test -p cashpilot-preferences-ui`. The SSR tests read the repository's
English, Spanish and Arabic app catalogs. To check the client target, use
`cargo check -p cashpilot-preferences-ui --target wasm32-unknown-unknown --no-default-features --features csr`.
