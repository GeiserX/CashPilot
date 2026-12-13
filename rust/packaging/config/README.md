# Generated configuration files

Every file here except this one is generated from the configuration schema in
`rust/crates/config/src/schema.rs`. Do not edit them by hand. After a schema
change, run:

```sh
cd rust
CPTEST_BLESS=1 cargo test -p cashpilot-config --test generated
```

Then commit the result. `cargo test` fails while a file here differs from the
schema, and `tests/lint.rs` fails while a shipped file names a variable the
schema does not know.

| File | What it is |
| --- | --- |
| `configuration.md` | The configuration reference: which value wins, the value grammar, and every variable |
| `ui.env.example` | Every dashboard variable, commented out, for `env_file` |
| `worker.env.example` | Every worker variable, commented out |
| `unraid-ui.xml`, `unraid-worker.xml`, `unraid-socket-proxy.xml` | The advanced `<Config>` fields for the Unraid templates |
| `compose-worker-environment.yml` | The worker's explicit compose environment list, so dashboard secrets never reach it |

The shipped docs, `.env.example` and Unraid templates still hold their 3.x
text. They adopt these files when the Rust images become the default.
