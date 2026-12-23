#!/usr/bin/env bash
# Give the Desktop build a version: the workspace version, which the macOS bundle and the
# Windows version resource show, and CASHPILOT_BUILD_TAG, which the application reports.
#
#   packaging/desktop/version.sh X.Y.Z    (or vX.Y.Z)
#
# Changes Cargo.toml and Cargo.lock of this checkout, so it is for a disposable CI runner.
set -euo pipefail
version=${1:-}
version=${version#v}
[[ "$version" =~ ^(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*)){2}$ ]] || { echo "::error::'$version' is not X.Y.Z" >&2; exit 2; }
cd "$(dirname "$0")/../.."

[ "$(grep -c '^version = "[^"]*"' Cargo.toml)" = 1 ] || { echo "::error::Cargo.toml must have one workspace version" >&2; exit 1; }
sed -i.bak -E "s/^version = \"[^\"]*\"/version = \"$version\"/" Cargo.toml
rm Cargo.toml.bak
cargo update --workspace
if [ -n "${GITHUB_ENV:-}" ]; then
	echo "CASHPILOT_BUILD_TAG=v$version" >> "$GITHUB_ENV"
fi
echo "The Desktop build has version $version"
