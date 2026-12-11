#!/usr/bin/env bash
set -euo pipefail

[[ "$DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]]
signer="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/$WORKFLOW@$GITHUB_REF"
issuer=https://token.actions.githubusercontent.com
ref="$IMAGE@$DIGEST"

verify_signature() {
  if [[ -n "${SIGNATURE_BUNDLE:-}" && -s "$SIGNATURE_BUNDLE" ]]; then
    cosign verify-blob-attestation \
      --bundle "$SIGNATURE_BUNDLE" \
      --digest "${DIGEST#sha256:}" --digestAlg sha256 \
      --type https://sigstore.dev/cosign/sign/v1 \
      --certificate-identity "$1" --certificate-oidc-issuer "$issuer"
  else
    cosign verify --certificate-identity "$1" --certificate-oidc-issuer "$issuer" "$ref"
  fi
}

verify_attestation() {
  if [[ -n "${ATTESTATION_BUNDLE:-}" && -s "$ATTESTATION_BUNDLE" ]]; then
    gh attestation verify "oci://index.docker.io/$ref" -R "$GITHUB_REPOSITORY" \
      --bundle "$ATTESTATION_BUNDLE" --signer-workflow "$GITHUB_REPOSITORY/$WORKFLOW"
  else
    gh attestation verify "oci://index.docker.io/$ref" -R "$GITHUB_REPOSITORY" \
      --bundle-from-oci --signer-workflow "$GITHUB_REPOSITORY/$WORKFLOW"
  fi
}

# Retry up to about a minute for transient registry or transparency-log hiccups.
# Just-pushed bundles are verified directly via SIGNATURE_BUNDLE / ATTESTATION_BUNDLE
# so verification does not wait on Docker Hub's eventually-consistent referrers API.
eventually() {
  local _
  for _ in 1 2 3 4 5 6; do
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
