# Browser desktop image

`drumsergio/cashpilot-browser-chrome` runs Google Chrome for the browser desktops: earners that
exist only as an extension run in it, apart from your own browser and behind the LAN fence.

| File | What it does |
|---|---|
| `Dockerfile` | Debian, TigerVNC, openbox and one exact Chrome, checked by its SHA-256 |
| `chrome-version.sh` | Prints Google's current Chrome and its checksums as build arguments |
| `entrypoint.sh` | Starts the display, then Chrome, and starts Chrome again when it closes |
| `check.sh` | The health check. The worker reads its line to see that the sandbox works |
| `policy.json` | Chrome's fixed policy: no remote control, no camera, no local network |
| `live-check.sh` | Starts the image from the worker's own create body and tests it |

The viewer relay `cashpilot-vnc-stdio` comes from `rust/crates/viewer-frames`. The display listens
on a Unix socket that only this relay uses. No network port is open, and the health check fails when Chrome's user opens one.

## Build and test it here

Run these in the repository's root, on a machine of the platform you build for. Emulation cannot run
Chrome's sandbox.

You need Linux on that platform, Docker 23 or newer with its socket at `/var/run/docker.sock`, your user in
the `docker` group, 2 GB of free memory, 5 GB of disk, `curl`, `jq` and Rust with `rustup`. For a
socket somewhere else, set both `DOCKER_SOCKET=/path/to/docker.sock` and
`DOCKER_HOST=unix:///path/to/docker.sock`: the build reads only the second. The check takes under a
minute.

```bash
arch=amd64 target=x86_64-unknown-linux-musl   # or: arch=arm64 target=aarch64-unknown-linux-musl
rustup target add "$target"
cargo build --manifest-path rust/Cargo.toml --release -p cashpilot-viewer-frames \
  --bin cashpilot-vnc-stdio --target "$target"
install -D "rust/target/$target/release/cashpilot-vnc-stdio" "rust/packaging/docker/bin/$arch/cashpilot-vnc-stdio"
docker build -f rust/packaging/docker/browser/Dockerfile -t cashpilot-browser-chrome:dev \
  $(rust/packaging/docker/browser/chrome-version.sh | sed 's/^/--build-arg /') rust/packaging/docker
cargo build --manifest-path rust/Cargo.toml -p cashpilot-browser-runtime --example create_body
rust/packaging/docker/browser/live-check.sh cashpilot-browser-chrome:dev rust/target/debug/examples/create_body
```

## Tags

A release publishes `MAJOR.MINOR.PATCH` and moves `MAJOR.MINOR`, the tag that the worker follows.
Each week `browser-image.yml` builds the newest release again with the current Chrome and Debian
packages and moves `MAJOR.MINOR` to it. There is no `latest` tag.
