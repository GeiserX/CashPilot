# Docker install compatibility

[reference.yml](reference.yml) records the 3.x installation interfaces. The
Rust tests in [config](../../crates/config/tests/lint.rs) check current image
pins, Compose hashes, environment names and Umbrel routes.

## Reading the reference

- The image commands, health checks and shell entrypoint describe both roles. Five Python module entry points cover users, backup, socket policy, migration and worker retirement. Umbrel also overrides the UI command to seed setup before starting Uvicorn. A replacement image has to account for these Python invocations.
- The four root Compose files plus CasaOS and Runtipi declare 23 services in total. Umbrel adds four. Unraid has 29 settings across three XML templates. Image pins, mount sources, target paths, publication addresses, dependencies and interpolation operators are significant. A release bump can require an intentional reference change.
- `shared` means Python modules copied into both images. The checker records active final-stage COPY instructions including destinations, ignoring commented examples. `ui_only` covers the remaining app modules. These are packaging groups. A module can be present without running. The 75 distinct literal environment names include 68 with the CashPilot prefix, plus Docker, TLS, timezone and probe inputs. Six per-chain endpoint names are derived separately.
- Each defaults list records the source module and access method for every lookup in source order. Repeated calls remain separate. An empty string and a YAML null distinguish an explicit empty default from no default. An equals sign introduces a source expression. The `required` entry marks a direct subscript. The latter can be inside a conditional. Module-qualified constants and ordered branches show additional fallback logic. Compose uses its own syntax, where `${NAME:-value}` handles both unset and empty inputs.

## Compatibility details

The UI image listens on 8080. Its fleet listener defaults to 8443 and accepts `off` in the application. Compose also interpolates the fleet setting into a port mapping, so a nonnumeric value there needs a separate mapping change. The worker command binds 8081. `CASHPILOT_WORKER_URL` overrides its advertised address, whose fallback uses `CASHPILOT_PORT`. Standard and build Compose expose 8081 internally. Fleet and worker-only Compose publish it on loopback by default.

Session signing prefers a usable explicit key, then the data directory's `.secret_key`, then a generated key. Credential encryption prefers the external key file, then the existing `.fernet_key`, then the environment key, then generation. An invalid named external file causes startup refusal. A nonblank fleet API key takes precedence over the shared `.fleet_key`. Token-only enrollment skips that file. Heartbeats prefer the worker's own key, then the enrollment token, then the fleet key. Other authenticated worker calls omit the token.

## Limits

The Home Assistant tree at `eb7d191` contains just a license and two images. The checker reports a gap and flags the arrival of standard add-on manifest or launcher filenames for review. There is no evidence here for HA options, ingress wiring or image compatibility.

This is a static baseline of known files. It cannot prove that a Rust implementation behaves the same. AST comparisons can flag equivalent rewrites and miss changes inside helpers or dynamically constructed lookups. They assume the current newline-terminated Python modules and Docker COPY layout. The shell and Dockerfile readers cover the current syntax. Store descriptions, proxy rules beyond socket and ownership settings, additional Compose files and host installer scripts are outside this comparison. Actual interpolation, filesystem permissions, migration, startup, health and connectivity still need runtime tests.
