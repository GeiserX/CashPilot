#!/usr/bin/env bash
# Give the Desktop build a version: the workspace version, which the macOS bundle and the
# Windows version resource show, and CASHPILOT_BUILD_TAG, which the application reports.
#
#   packaging/desktop/version.sh X.Y.Z    (without a leading v)
#
# Changes Cargo.toml and Cargo.lock of this checkout, so it is for a disposable CI runner.
set -euo pipefail
version=${1:-}
[[ "$version" =~ ^(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}$ ]] || { echo "::error::'$version' is not X.Y.Z" >&2; exit 2; }
cd "$(dirname "$0")/../.."

[ "$(grep -c '^version = "[^"]*"' Cargo.toml)" = 1 ] || { echo "::error::Cargo.toml must have one workspace version" >&2; exit 1; }
# Both files change, or neither does.
backup=$(mktemp -d)
changed=
finish() {
	if [ -z "$changed" ]; then cp "$backup/Cargo.toml" "$backup/Cargo.lock" .; fi
	rm -rf -- "$backup"
}
cp Cargo.toml Cargo.lock "$backup/"
trap finish EXIT
sed -E "s/^version = \"[^\"]*\"/version = \"$version\"/" "$backup/Cargo.toml" > Cargo.toml
cargo update --workspace
if [ -n "${GITHUB_ENV:-}" ]; then
	echo "CASHPILOT_BUILD_TAG=v$version" >> "$GITHUB_ENV"
fi
changed=1
echo "The Desktop build has version $version"
