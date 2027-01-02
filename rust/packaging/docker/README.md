# Linux images

The server and worker images start with `serve`. For the offline health
replay, `smoke.sh` explicitly runs each binary with `--disposable` instead.
Only the replay uses the synthetic health snapshots below.

## Build from source with Compose

Start in the repository root on an amd64 or arm64 Linux host with glibc,
GCC with static libc, Rust via rustup and Docker Compose 2.24 or newer.
Install the WebAssembly target and the matching CLI once per toolchain
or lockfile change.

```bash
rustup target add wasm32-unknown-unknown
version=$(awk -F'"' '$1 == "name = " && $2 == "wasm-bindgen" { getline; print $2 }' rust/Cargo.lock)
cargo install wasm-bindgen-cli --version "=$version" --locked
```

After each source change, run both commands from the repository root.

```bash
bash scripts/prepare-compose-build.sh
docker compose -f docker-compose.build.yml up -d --build
```

The script compiles the server, worker, socket proxy and environment helper.
It builds both web dashboards, renders the socket policy with the worker
and stages the release Dockerfiles and their inputs in `rust/target/compose`.
Compose uses that directory to build the three native development images.
The regular `docker-compose.yml` uses published images and needs no compiler.

## Prepare the two local images

Use a clean Linux machine with Bash, GNU coreutils, `gcc`, a local Docker
Engine on the default Unix endpoint and a local builder with a cached,
trusted copy of each base image that the Dockerfiles here pin by digest
(`debian`, and `codeswhat/sockguard` for the socket proxy). Use a clean machine with no registry
credentials or remote builders. The server and socket-proxy images build with
`--network=none`, while the worker image uses `--network=default` so
`Dockerfile.worker` can install `nftables`, `iptables` and `ca-certificates`
from Debian apt; keep the machine online only for the worker image build, then
disconnect it before running `packaging/docker/smoke.sh`. Build network settings
alone cannot prevent a builder from resolving a missing base.
The digests pin the tested bases. Record their local image IDs when comparing runs.

Start in `rust/` with trusted, native Linux executables already available in
`target/release/` and both generated web distributions (`apps/web/dist-csr` and
`apps/web/dist-hydrate`) already built or transferred before disconnecting.
Building the web distributions requires the `wasm32-unknown-unknown` target, a
`wasm-bindgen` CLI matching the exact crate version in `rust/Cargo.lock`, and
cached Cargo dependencies (`sh apps/web/build.sh csr` and
`sh apps/web/build.sh hydrate`); see
[rust/apps/web/README.md](../../apps/web/README.md#wasm-builds). Use the default
features and an architecture, loader, glibc and shared libraries compatible with
that base. No Rust compiler or application source is needed in the build
context; the host compiles `../app/shim/cashpilot-env.c` into the staged worker
context before `docker build`.

```bash
(
  set -eu
  stage=$(mktemp -d)
  trap 'rm -rf -- "$stage"' EXIT
  export HOME="$stage" DOCKER_CONFIG="$stage/config"
  unset DOCKER_HOST DOCKER_CONTEXT DOCKER_TLS_VERIFY DOCKER_CERT_PATH BUILDX_BUILDER BUILDKIT_HOST
  awk '$1 == "FROM" && $2 ~ /@sha256:/ { print $2 }' packaging/docker/Dockerfile* | sort -u |
    xargs -n 1 docker image inspect --format '{{.Id}}'
  for role in server worker; do
    recipe=Dockerfile
    if [ "$role" = worker ]; then recipe=Dockerfile.worker; fi
    mkdir "$stage/$role"
    install -m 0644 "packaging/docker/$recipe" "$stage/$role/Dockerfile"
    install -m 0644 packaging/docker/probe.sh "$stage/$role/"
    install -m 0755 packaging/docker/entrypoint.sh "$stage/$role/"
    install -m 0755 packaging/docker/cashpilot-cli.sh "$stage/$role/"
    install -m 0755 packaging/docker/compat-python.sh "$stage/$role/"
    if [ "$role" = server ]; then
      cp -R ../services "$stage/$role/services"
      mkdir -p "$stage/$role/scripts"
      install -m 0644 ../scripts/cashpilot-gvisor "$stage/$role/scripts/cashpilot-gvisor"
      install -m 0644 ../scripts/cashpilot-vm "$stage/$role/scripts/cashpilot-vm"
      mkdir -p "$stage/$role/app/i18n" "$stage/$role/web"
      cp ../app/i18n/*.json "$stage/$role/app/i18n/"
      install -m 0644 ../app/themes.json "$stage/$role/app/themes.json"
      cp -R ../app/static "$stage/$role/app/static"
      cp -R apps/web/dist-csr "$stage/$role/web/dist-csr"
      cp -R apps/web/dist-hydrate "$stage/$role/web/dist-hydrate"
    fi
    if [ "$role" = worker ]; then
      gcc -static -Os -s -Wall -Werror -o "$stage/$role/cashpilot-env" ../app/shim/cashpilot-env.c
    fi
    install -m 0755 "target/release/cashpilot-$role" "$stage/$role/"
    # The worker image installs its firewall tools, so only that build gets a network.
    network=none
    if [ "$role" = worker ]; then network=default; fi
    docker build --pull=false --network="$network" --load \
      -t "cashpilot-rust-$role:disposable" "$stage/$role"
  done
  mkdir "$stage/socket-proxy"
  install -m 0644 packaging/docker/Dockerfile.socket-proxy "$stage/socket-proxy/Dockerfile"
  install -m 0755 target/release/cashpilot-socket-proxy "$stage/socket-proxy/"
  target/release/cashpilot-worker policy render --out "$stage/socket-proxy"
  docker build --pull=false --network=none --load \
    -t "cashpilot-rust-socket-proxy:disposable" "$stage/socket-proxy"
)
```

## Smoke and measure

From `rust/`, with only those local images, run the following command.

```bash
packaging/docker/smoke.sh
```

The script checks declared ports and volumes, then starts four fresh
containers by local image ID with pulls disabled. It ignores host Docker
configuration, drops capabilities, runs as UID 1000 with a read-only root,
disables external networking and uses private tmpfs mounts at `/data`,
`/fleet` and `/tmp`. There are no host mounts, published ports or credentials.
The host CLI needs access to its local engine. Neither application gets that
access.

Each role first has no observations and must return HTTP 503 with
`{"status":"unavailable"}`. The second run supplies a synthetic
`--state-json` snapshot and requires HTTP 200 with the expected compact JSON.
The worker's reachable Docker state is simulated. The Bash probe sends
a direct HTTP/1.1 GET to `127.0.0.1` inside the container and reads the
response through connection close. It handles these two small, fixed-length
responses only. Docker's own health check accepts only 200, so an image
started without a snapshot will eventually be marked unhealthy.

Probes have a three-second timeout. The harness starts at most ten probes
per case within 15 seconds of invoking Docker start, with a 200 ms retry
delay. Each Docker CLI call has an eight-second timeout and two seconds
of kill grace. A final call may extend past the startup budget. Exit, HUP,
INT and TERM trigger cleanup of the recorded container and its anonymous
volumes. A daemon failure or forced interruption before Docker records the
container ID can leave state behind. Use a disposable engine. The harness
leaves the preloaded images in place.

On success stdout contains four tab-separated rows plus the header. Use the
exit status to distinguish a complete run from partial results.

- `image_bytes` is Docker's local image size including shared layers, counted
  separately for each image.
- `pid1_rss_kib` samples the Rust process's Linux `VmRSS` after the response.
  It excludes probe processes and does not measure peak or total cgroup usage.
- `start_to_response_ms` measures from just before Docker start through the
  first matching response using host uptime at 10 ms resolution. It includes
  CLI, engine, exec and retry overhead. Creation and image assembly are excluded.

## Compatibility boundary

The [install baseline](../../compat/install/README.md) at `c3c833f4` declares
server TCP ports 8080 and 8443, worker TCP port 8081 and only the `/data`
image volume for each role. Compose supplies `/fleet` separately. The recipes
match that metadata, the `/app` workdir, health path and health check schedule.
The [disposable Rust listeners](../../crates/health/README.md) bind only
container loopback on 8080 and 8081. Nothing listens on 8443. The smoke
checks invoke the probe directly without waiting for Docker's health timer.

The 4.0 recipes include the `entrypoint.sh` ownership repair and `setpriv`
privilege drop (skipping under `--user`), the `/usr/local/bin/cashpilot` CLI
alias, the worker's compatibility `/usr/local/bin/python` shim (D8), and
`Dockerfile.socket-proxy` with its baked sockguard policy and digest file.
There is still no live scheduler, database, Docker control, heartbeat, fleet
TLS, migration or deployment integration in this disposable exercise. Do not
substitute these tags into existing installations, attach real state or infer
readiness from synthetic responses.
