# cashpilot-bundled-assets

Compile-time packaged runtime assets for CashPilot Rust binaries:

- Service catalog YAMLs, `_ratings.yml`, and `_i18n/<locale>.yml` overlays from `services/`
- UI locale tables from `app/i18n/*.json`
- Theme registry from `app/themes.json`
- Static assets from `app/static/**`

`build.rs` reads these files at compile time and embeds compressed archives into
the crate. Runtime code never reads `CARGO_MANIFEST_DIR` or walks relative
checkout directories.
