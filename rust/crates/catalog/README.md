# cashpilot-catalog

Load a snapshot with `Catalog::load(path_to_services)`. The path is the directory
containing the category folders, `_ratings.yml` and `_i18n/`. Build a new snapshot
to reload it. The library reads local files only.

- `services()` includes every accepted status. `visible()` selects active and beta.
  Both retain the stable priority order from the Python loader. `by_category()`
  groups the full list in first-seen order. `get(slug)` returns the last match.
- `Service::source()` exposes the original bytes. `data()` exposes the English
  document with the loader's validation and normalization applied. `rating()`
  returns the separate computed grade, evidence and summary.
- Once the caller identifies a collector's account key, pass its presence to
  `Service::account_stream_eligible(key_present)`. A present key always qualifies,
  even when empty. A default endpoint qualifies without the key only when
  `collector.account_setting_optional` is true. An explicit non-boolean rejects
  the service, including null. Omitting the field leaves the document unchanged.
- `diagnostics()` reports skipped files and dropped optional fields. Treat any
  diagnostic as a problem when validating a release catalog.
- `Overlay::load(path_to_services, tag)` reads one locale. Reuse it across
  services with `localized(service)` or `service_strings(service)`. Only approved
  display strings with a matching source hash change. `Catalog::strings()`
  returns the English source table for visible services.

The compatibility target is the shipped service set. Rust uses serde_norway
for YAML, regex for patterns and url for URL parsing. New input using PyYAML
implicit scalar types, Python-specific regex syntax or unusual URLs may be
interpreted differently.
The crate does not handle deployments, runtime secrets or process signals.

## Compatibility checks

`cargo test -p cashpilot-catalog` includes the six Storj account settings cases.
For the full catalog check set `CASHPILOT_407_ASSETS` to a checkout of 93dda27bb
and run `cargo test -p cashpilot-catalog --test parity python_parity -- --ignored`.

The 1,787 SHA-256 digests in `tests/catalog-407.sha256.bin` follow the order of
`tests/reference.py` at that revision. They cover slugs, visibility, categories,
English strings, 81 services and grades, the locale list and 1,620 localized
views. Each 32-byte digest covers one compact UTF-8 JSON record with field order intact.
The test encodes floating-point values by their exact bits before hashing.
