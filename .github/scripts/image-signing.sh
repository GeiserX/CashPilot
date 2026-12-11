#!/usr/bin/env bash
set -euo pipefail

[[ "$DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]]
signer="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/$WORKFLOW@$GITHUB_REF"
issuer=https://token.actions.githubusercontent.com
ref="$IMAGE@$DIGEST"

verify_signature() {
  cosign verify --certificate-identity "$1" --certificate-oidc-issuer "$issuer" "$ref"
}

verify_attestation() {
  gh attestation verify "oci://index.docker.io/$ref" -R "$GITHUB_REPOSITORY" \
    --bundle-from-oci --signer-workflow "$GITHUB_REPOSITORY/$WORKFLOW"
}

# Docker Hub can list a just-pushed signature or attestation late: the release
# run of 2026-12-04 checked 0.7 s after the push and found neither, and the run
# of 2026-12-11 still found no signature 65 s after the push, although both
# bundles were listed a few minutes later. Ask again for up to five minutes.
eventually() {
  local _
  for _ in $(seq 30); do
    if "$@" > /dev/null 2>&1; then return 0; fi
    sleep "${VERIFY_RETRY_SECONDS:-10}"
  done
  "$@" > /dev/null
}

case "$1" in
  plan)
    sign=false attest=false
    if ! verify_signature "$signer" > /dev/null 2>&1; then sign=true; fi
    if ! verify_attestation > /dev/null 2>&1; then attest=true; fi
    {
      echo "sign=$sign"
      echo "attest=$attest"
    } >> "$GITHUB_OUTPUT"
    ;;
  verify)
    status=0
    eventually verify_signature "$signer" || status=1
    if verify_signature "$signer-not" > /dev/null 2>&1; then
      echo "::error::cosign accepted a signer that did not sign $ref"
      status=1
    fi
    eventually verify_attestation || status=1
    exit "$status"
    ;;
  *) exit 2 ;;
esac
