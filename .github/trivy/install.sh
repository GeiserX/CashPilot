#!/usr/bin/env bash
# Install the pinned Trivy release binary for this runner, after checking its
# SHA-256 against the release's checksums file, whose Sigstore signature
# was verified when pinning this version.
set -euo pipefail
version=0.76.2
case "$(uname -m)" in
x86_64) archive="trivy_${version}_Linux-64bit.tar.gz" sha="bc0fc726e017b8927a62b2d3531d7a84ee01769daf5c99ed866dced54089fdbf" ;;
aarch64) archive="trivy_${version}_Linux-ARM64.tar.gz" sha="ab9d51f86e6a5fb936f605faff6b593ac51bc378fff4d3e8b9d58358b9c367c3" ;;
*)
	echo "::error::no pinned Trivy for $(uname -m)"
	exit 1
	;;
esac
cd "$RUNNER_TEMP"
curl -fsSL --retry 3 -o "$archive" \
	"https://github.com/aquasecurity/trivy/releases/download/v${version}/${archive}"
echo "${sha}  ${archive}" | sha256sum -c -
tar -xzf "$archive" trivy
sudo install -m 0755 trivy /usr/local/bin/trivy
trivy --version
