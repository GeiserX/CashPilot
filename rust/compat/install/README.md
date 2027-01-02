# Docker install compatibility

[reference.yml](reference.yml) records the 3.x installation interfaces. The
Rust tests in [config](../../crates/config/tests/lint.rs) check current image
pins, Compose hashes and environment names. The Umbrel test compares the
`PROXY_AUTH_WHITELIST` recorded in `reference.yml` with the expected worker
routes. It does not read a current Umbrel checkout.

## Reading the reference

- The image commands, health checks and shell entrypoint describe both roles. Five Python module entry points cover users, backup, socket policy, migration and worker retirement. Umbrel also overrides the UI command to seed setup before starting Uvicorn. A replacement image has to account for these Python invocations.
- The four root Compose files plus CasaOS and Runtipi declare 23 services in total. Umbrel adds four. Unraid has 29 settings across three XML templates. Image pins, mount sources, target paths, publication addresses, dependencies and interpolation operators are significant. A release bump can require an intentional reference change.
- `shared` means Python modules copied into both images. The reference lists active final-stage COPY instructions and their destinations. `ui_only` covers the remaining app modules. These are packaging groups. A module can be present without running. The 75 distinct literal environment names include 68 with the CashPilot prefix, plus Docker, TLS, timezone and probe inputs. Six per-chain endpoint names are derived separately.
- Each defaults list records the source module and access method for every lookup in source order. Repeated calls remain separate. An empty string and a YAML null distinguish an explicit empty default from no default. An equals sign introduces a source expression. The `required` entry marks a direct subscript. The latter can be inside a conditional. Module-qualified constants and ordered branches show additional fallback logic. Compose uses its own syntax, where `${NAME:-value}` handles both unset and empty inputs.

## Compatibility details

The UI image listens on 8080. Its fleet listener defaults to 8443 and accepts `off` in the application. Compose also interpolates the fleet setting into a port mapping, so a nonnumeric value there needs a separate mapping change. The worker command binds 8081. `CASHPILOT_WORKER_URL` overrides its advertised address, whose fallback uses `CASHPILOT_PORT`. Standard and build Compose expose 8081 internally. Fleet and worker-only Compose publish it on loopback by default.

Session signing prefers a usable explicit key, then the data directory's `.secret_key`, then a generated key. Credential encryption prefers the external key file, then the existing `.fernet_key`, then the environment key, then generation. An invalid named external file causes startup refusal. A nonblank fleet API key takes precedence over the shared `.fleet_key`. Token-only enrollment skips that file. Heartbeats prefer the worker's own key, then the enrollment token, then the fleet key. Other authenticated worker calls omit the token.

## Limits

The Home Assistant tree at `eb7d191` contained only a license and two images.
It provided no add-on manifest or launcher to verify options, ingress or
image compatibility. No test checks that repository for new manifests or
launchers.

The reference describes the files at the revisions in its header. It does
not track later changes to Dockerfiles, Compose files or installer scripts.
Interpolation, permissions, migration, startup, health and connectivity still
need runtime tests.
