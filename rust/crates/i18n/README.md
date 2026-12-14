# cashpilot-i18n

The library takes decoded JSON from its host. It does no filesystem access,
network requests, OS detection or browser work. The host owns the catalog
data and can retain one borrowed `Catalog` per language.

- `LANGUAGES` lists the 20 picker codes and names in order. `direction` takes
  a canonical code. Only Arabic uses RTL.
- `resolve` tries an exact saved preference, the `cp-lang` cookie, weighted
  Accept-Language tags and finally English. `resolve_available` also takes
  a predicate for installed locales. `resolve_desktop` takes the saved
  preference and ordered OS and webview tag lists.
- `Catalog::web` takes a locale, English object and translated object.
  `Catalog::desktop` also takes the separate source hashes. Missing files
  can be supplied as JSON null. `lookup` returns the selected template.
  `t` formats it, escaping argument values for trusted web `_html` keys.
  Treat other returned strings as plain text.
- `format_message` and `format_desktop` accept a locale, template and JSON
  object of string or numeric parameters. The supported ICU subset covers
  interpolation, nested select and plural, exact integer matches, apostrophe
  quoting and scoped `#`. Malformed input or nesting over 64 levels returns
  the original template. Desktop uses localized number grouping and sends
  fractional counts to the other branch.
- `LanguageChanges` serializes picker submissions. The host executes each
  returned `Action::Save` and reports its result with `finished`. The
  returned `Finished` says whether that write failed, so the host can alert,
  and separately gives the next action: save a queued choice, reload after
  a successful final write, or wait.

## Compatibility tests

Run `cargo test -p cashpilot-i18n` from the Rust workspace in the CashPilot
checkout. Tests read the existing `app/i18n` catalogs and two JSON fixtures
under `tests/fixtures` at repository root. CashPilot c3c833f4 has 39 shared
formatting rows plus four checks in `scripts/i18n_format_check.mjs`. The
overlapping-save check exercises the action sequence without a browser.
The CLDR fixture has 248 inputs per locale. The desktop test data comes
from CashPilot-Desktop 26eaf87a, `internal/i18n/testdata/vectors.json`,
with 38 formatting cases and 14 tag matches.
