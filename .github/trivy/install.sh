#!/usr/bin/env bash
# Install the pinned Trivy release binary, after checking its SHA-256.
# TRIVY_VERSION and TRIVY_SHA256 come from the workflow's env.
set -euo pipefail
: "${TRIVY_VERSION:?}" "${TRIVY_SHA256:?}"
archive="trivy_${TRIVY_VERSION}_Linux-64bit.tar.gz"
cd "$RUNNER_TEMP"
curl -fsSL --retry 3 -o "$archive" \
	"https://github.com/aquasecurity/trivy/releases/download/v${TRIVY_VERSION}/${archive}"
echo "${TRIVY_SHA256}  ${archive}" | sha256sum -c -
tar -xzf "$archive" trivy
sudo install -m 0755 trivy /usr/local/bin/trivy
trivy --version
