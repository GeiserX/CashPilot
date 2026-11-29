#!/usr/bin/env bash
# Install the pinned Trivy release binary for this runner, after checking its
# SHA-256. TRIVY_VERSION and the two TRIVY_SHA256_* values come from the
# workflow's env.
set -euo pipefail
: "${TRIVY_VERSION:?}" "${TRIVY_SHA256_AMD64:?}" "${TRIVY_SHA256_ARM64:?}"
case "$(uname -m)" in
x86_64) archive="trivy_${TRIVY_VERSION}_Linux-64bit.tar.gz" sha="$TRIVY_SHA256_AMD64" ;;
aarch64) archive="trivy_${TRIVY_VERSION}_Linux-ARM64.tar.gz" sha="$TRIVY_SHA256_ARM64" ;;
*)
	echo "::error::no pinned Trivy for $(uname -m)"
	exit 1
	;;
esac
cd "$RUNNER_TEMP"
curl -fsSL --retry 3 -o "$archive" \
	"https://github.com/aquasecurity/trivy/releases/download/v${TRIVY_VERSION}/${archive}"
echo "${sha}  ${archive}" | sha256sum -c -
tar -xzf "$archive" trivy
sudo install -m 0755 trivy /usr/local/bin/trivy
trivy --version
