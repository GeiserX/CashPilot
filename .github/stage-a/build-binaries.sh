#!/usr/bin/env bash
# Build the CashPilotClub 4.0 Linux binaries and web files from ONE commit, for local test images.
# Publishes nothing. The result is one .tar.gz that build-images.sh turns into images.
#
#   build-binaries.sh --repo DIR --commit SHA --arch amd64|arm64 --out FILE.tar.gz [--version 4.0.0]
#                     [--work DIR] [--jobs 4] [--lock FILE]... [--toolchain VERSION]
#
# Runs on Linux (same architecture: plain cargo) or on macOS / another architecture (cargo-zigbuild).
# Every tool it needs beyond git, curl, python3 and a C compiler goes into --work, with its own
# RUSTUP_HOME, so it changes nothing in the box's own Rust install. Delete --work to clean up.
# --lock may be given more than once: the build takes the first free one (shared build slots).
set -euo pipefail
umask 022

repo='' commit='' arch='' out='' version=4.0.0 work='' jobs=4 toolchain=1.100.1
locks=()
while [ $# -gt 0 ]; do
    case "$1" in
        --repo) repo=$2; shift 2 ;;
        --commit) commit=$2; shift 2 ;;
        --arch) arch=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        --version) version=$2; shift 2 ;;
        --work) work=$2; shift 2 ;;
        --jobs) jobs=$2; shift 2 ;;
        --lock) locks+=("$2"); shift 2 ;;
        --toolchain) toolchain=$2; shift 2 ;;
        -h | --help) sed -n '2,13p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 64 ;;
    esac
done
[ -n "$repo" ] && [ -n "$commit" ] && [ -n "$out" ] || { sed -n '2,13p' "$0" >&2; exit 64; }
case "$arch" in
    amd64) triple=x86_64-unknown-linux-gnu ;;
    arm64) triple=aarch64-unknown-linux-gnu ;;
    *) echo "--arch must be amd64 or arm64" >&2; exit 64 ;;
esac
commit=$(git -C "$repo" rev-parse --verify "${commit}^{commit}")
work=${work:-$HOME/scratch/cp-stage-a-build}
mkdir -p "$work" "$(dirname "$out")"
work=$(cd "$work" && pwd)
out=$(cd "$(dirname "$out")" && pwd)/$(basename "$out")
src=$work/src-$arch
say() { printf '[build %s] %s\n' "$(date -u +%H:%M:%S)" "$*"; }

say "source $commit, target $triple, version $version"
rm -rf "$src"
mkdir -p "$src"
git -C "$repo" archive "$commit" | tar -x -C "$src"

export RUSTUP_HOME=$work/rustup CARGO_HOME=$work/cargo
export PATH=$CARGO_HOME/bin:$work/bin:$PATH
export CARGO_BUILD_JOBS=$jobs CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0
export CARGO_TARGET_DIR=$work/target
unset RUSTC_WRAPPER RUSTUP_TOOLCHAIN
mkdir -p "$work/bin"
if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    say "installing Rust $toolchain into $work"
    curl -fsSL https://sh.rustup.rs -o "$work/rustup-init.sh"
    sh "$work/rustup-init.sh" -y -q --no-modify-path --profile minimal --default-toolchain "$toolchain" >/dev/null
fi
rustup -q toolchain install "$toolchain" --profile minimal >/dev/null
rustup -q default "$toolchain" >/dev/null
rustup -q target add "$triple" wasm32-unknown-unknown

# The release job writes the version into the workspace, then every binary reports it.
python3 - "$src/rust/Cargo.toml" "$version" <<'PY'
import pathlib, re, sys
path = pathlib.Path(sys.argv[1])
new, count = re.subn(r'(?m)^version = "[^"]*"$', 'version = "%s"' % sys.argv[2], path.read_text(encoding="utf-8"))
if count != 1:
    sys.exit("could not set the Rust workspace version")
path.write_text(new, encoding="utf-8")
PY
cd "$src/rust"
cargo update --workspace --quiet

bindgen=$(awk '/^name = "wasm-bindgen"$/{getline; gsub(/version = |"/, ""); print; exit}' Cargo.lock)
if [ "$("$work/bin/wasm-bindgen" --version 2>/dev/null || true)" != "wasm-bindgen $bindgen" ]; then
    case "$(uname -s)-$(uname -m)" in
        Darwin-arm64) host=aarch64-apple-darwin ;;
        Linux-x86_64) host=x86_64-unknown-linux-musl ;;
        Linux-aarch64) host=aarch64-unknown-linux-gnu ;;
        *) echo "no ready-made wasm-bindgen for this box" >&2; exit 1 ;;
    esac
    base=https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$bindgen
    name=wasm-bindgen-$bindgen-$host
    curl -fsSL "$base/$name.tar.gz" -o "$work/wb.tar.gz"
    want=$(curl -fsSL "$base/$name.tar.gz.sha256sum" | awk '{print $1}')
    got=$(python3 -c 'import hashlib,sys; print(hashlib.sha256(open(sys.argv[1],"rb").read()).hexdigest())' "$work/wb.tar.gz")
    [ -n "$want" ] && [ "$want" = "$got" ] || { echo "wasm-bindgen checksum mismatch" >&2; exit 1; }
    tar -xzf "$work/wb.tar.gz" -C "$work"
    install -m 0755 "$work/$name/wasm-bindgen" "$work/bin/wasm-bindgen"
fi

native=0
case "$(uname -s)-$(uname -m)-$arch" in Linux-x86_64-amd64 | Linux-aarch64-arm64) native=1 ;; esac
if [ $native = 0 ] && [ ! -x "$work/zig/bin/cargo-zigbuild" ]; then
    say "installing zig and cargo-zigbuild into $work"
    python3 -m venv "$work/zig"
    "$work/zig/bin/pip" -q install --only-binary=:all: ziglang==0.15.2 cargo-zigbuild
fi
say "fetching crates"
cargo fetch --locked --quiet

# Everything from here on uses the CPU, so it runs inside one shared slot when --lock is given.
cat > "$work/build-$arch.sh" <<'INNER'
set -euo pipefail
start=$(date +%s)
pkgs="-p cashpilot-server -p cashpilot-worker -p cashpilot-socket-proxy"
if [ "$NATIVE" = 1 ]; then
    # shellcheck disable=SC2086
    cargo build --locked --release $pkgs --target "$TRIPLE"
else
    # glibc 2.36 = Debian 12. The images are Debian 13, so this also runs there.
    export PATH=$WORK/zig/bin:$PATH
    # shellcheck disable=SC2086
    cargo zigbuild --locked --release $pkgs --target "$TRIPLE.2.36"
fi
echo "binaries: $(($(date +%s) - start)) s"
start=$(date +%s)
sh apps/web/build.sh csr
sh apps/web/build.sh hydrate
echo "web: $(($(date +%s) - start)) s"
INNER
export NATIVE=$native TRIPLE=$triple WORK=$work
run=(nice -n 10 bash "$work/build-$arch.sh")
if [ ${#locks[@]} -eq 0 ]; then
    "${run[@]}"
else
    # Exit 75 of the lock tool means "slot busy". The build itself never returns 75.
    rc=75
    for _ in $(seq 1 180); do
        for slot in "${locks[@]}"; do
            rc=0
            if command -v lockf >/dev/null; then lockf -k -t 5 "$slot" "${run[@]}" </dev/null || rc=$?
            else flock -E 75 -w 5 "$slot" "${run[@]}" </dev/null || rc=$?; fi
            [ $rc -eq 75 ] || break 2
        done
    done
    [ $rc -eq 0 ] || { echo "build failed or no free slot (exit $rc)" >&2; exit "$rc"; }
fi

say "packing $out"
stage=$work/stage-$arch
rm -rf "$stage"
mkdir -p "$stage/web" "$stage/app/i18n" "$stage/bin"
for name in server worker socket-proxy; do
    install -m 0755 "$CARGO_TARGET_DIR/$triple/release/cashpilot-$name" "$stage/bin/"
done
cp -R apps/web/dist-csr apps/web/dist-hydrate "$stage/web/"
cp -R ../services "$stage/services"
cp ../app/i18n/*.json "$stage/app/i18n/"
cp ../app/themes.json "$stage/app/"
cp -R ../app/static "$stage/app/static"
cp ../app/shim/cashpilot-env.c "$stage/"
cp -R packaging/docker "$stage/docker"
cp ../Dockerfile.tunnel "$stage/docker/"
cp -R ../tunnel "$stage/docker/tunnel"
mkdir -p "$stage/docker/scripts"
cp ../scripts/cashpilot-gvisor ../scripts/cashpilot-vm "$stage/docker/scripts/"
cp ../docker-compose.yml ../docker-compose.worker.yml ../docs/backup-restore.md ../docs/backup.md "$stage/"
printf 'commit=%s\nversion=%s\narch=%s\nbuilt=%s\nnative=%s\n' "$commit" "$version" "$arch" "$(date -u +%Y-%m-%dT%H:%MZ)" "$native" > "$stage/BUILD"
COPYFILE_DISABLE=1 tar -czf "$out" -C "$stage" .
say "done: $out ($(du -h "$out" | cut -f1))"
