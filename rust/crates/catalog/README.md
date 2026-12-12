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
interpreted differently. Keep Python validation in CI for new catalog entries.
The crate does not handle deployments, runtime secrets or process signals.

## Standalone checks

Run from this directory with dependencies already cached. The differential test
uses Python 3.12+ with PyYAML and MarkupSafe. Set `PYTHON` to select an interpreter.

```sh
cargo fmt --check
cargo clippy --offline -j2 --all-targets -- -D warnings
cargo test --offline -j2
uv run --offline --no-project --python 3.12 --with pyyaml --with markupsafe \
  cargo test --offline -j2 --test parity python_parity -- --ignored --nocapture
```

The differential test imports the checkout's Python loader and grading code.
It compares ordered records, category groups, visibility, grades, the English
string table and full localized records for every supported locale. The Python
reference runs with a network audit hook. No generated catalog is checked in.

The separate hosted check compares six synthetic Storj cases with the
`account_setting` function from `254ec122f98d9f741be9c400f5fe8b3c86693400`.
It verifies the collector module's SHA-256 and isolates the function without
importing the application. Point it at a local checkout of that commit.

```sh
CASHPILOT_MAPPING_REFERENCE=/path/to/mapping-reference \
  cargo test --locked --offline -p cashpilot-catalog --test hosted -- --ignored
```
