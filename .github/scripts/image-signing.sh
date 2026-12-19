#!/usr/bin/env bash
set -euo pipefail

[[ "$DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]]
signer="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/$WORKFLOW@${GITHUB_REF:-}"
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

# Retry up to $1 intervals (default 10 s each) for transient registry or
# transparency-log hiccups. Just-pushed bundles use the ~1 min fast path;
# the referrers fallback (resumed runs) uses ~2 min.
eventually() {
  local tries="$1"
  shift
  local _
  for _ in $(seq "$tries"); do
    if "$@" > /dev/null 2>&1; then return 0; fi
    sleep "${VERIFY_RETRY_SECONDS:-10}"
  done
  "$@" > /dev/null
}

sign_image() {
  local max_attempts="${SIGN_MAX_ATTEMPTS:-3}"
  local -a delays
  read -ra delays <<< "${SIGN_RETRY_DELAYS:-15 45}"
  local bundle="$RUNNER_TEMP/cosign-signature-${DIGEST#sha256:}.sigstore.json"
  local attempt delay idx
  for attempt in $(seq "$max_attempts"); do
    if (( attempt > 1 )); then
      idx=$((attempt - 2))
      if (( ${#delays[@]} == 0 )); then
        delay=0
      elif (( idx < ${#delays[@]} )); then
        delay="${delays[$idx]}"
      else
        delay="${delays[$((${#delays[@]} - 1))]}"
      fi
      if [[ "$delay" != "0" ]]; then
        sleep "$delay"
      fi
      # Re-check the registry before retrying so we do not double-sign if the
      # earlier attempt actually landed before returning an error.
      if SIGNATURE_BUNDLE="" verify_signature "$signer" > /dev/null 2>&1; then
        rm -f "$bundle"
        return 0
      fi
    fi
    rm -f "$bundle"
    if cosign sign --yes --bundle "$bundle" "$ref"; then
      echo "bundle=$bundle" >> "$GITHUB_OUTPUT"
      return 0
    fi
    rm -f "$bundle"
  done
  return 1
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
  sign)
    sign_image
    ;;
  check-attest)
    if [[ -n "${RETRY_DELAY:-}" && "${RETRY_DELAY}" != "0" ]]; then
      sleep "$RETRY_DELAY"
    fi
    attest=true
    if ATTESTATION_BUNDLE="" verify_attestation > /dev/null 2>&1; then
      attest=false
    fi
    echo "attest=$attest" >> "$GITHUB_OUTPUT"
    ;;
  verify)
    failed=0
    if [[ "${PLAN_OUTCOME:-}" == "failure" ]]; then
      echo "::error::signing plan failed (step: plan); skipping verification wait for $ref"
      failed=1
    fi
    if [[ "${SIGN_OUTCOME:-}" == "failure" ]]; then
      echo "::error::image signing failed after retries (step: sign); skipping verification wait for $ref"
      failed=1
    fi
    if [[ "${ATTEST_OUTCOME:-}" == "failure" ]] \
      && [[ "${ATTEST_RETRY_2_OUTCOME:-}" != "success" ]] \
      && [[ "${ATTEST_CHECK_2_NEEDED:-}" != "false" ]] \
      && [[ "${ATTEST_RETRY_3_OUTCOME:-}" != "success" ]] \
      && [[ "${ATTEST_CHECK_3_NEEDED:-}" != "false" ]]; then
      failed_step="attest"
      if [[ "${ATTEST_RETRY_3_OUTCOME:-}" == "failure" ]]; then
        failed_step="attest-retry-3"
      elif [[ "${ATTEST_RETRY_2_OUTCOME:-}" == "failure" ]]; then
        failed_step="attest-retry-2"
      fi
      echo "::error::provenance attestation failed after retries (step: $failed_step); skipping verification wait for $ref"
      failed=1
    fi
    if (( failed )); then
      exit 1
    fi

    sig_tries=12
    if [[ -n "${SIGNATURE_BUNDLE:-}" && -s "$SIGNATURE_BUNDLE" ]]; then
      sig_tries=6
    fi
    att_tries=12
    if [[ -n "${ATTESTATION_BUNDLE:-}" && -s "$ATTESTATION_BUNDLE" ]]; then
      att_tries=6
    fi

    status=0
    eventually "$sig_tries" verify_signature "$signer" || status=1
    if verify_signature "$signer-not" > /dev/null 2>&1; then
      echo "::error::cosign accepted a signer that did not sign $ref"
      status=1
    fi
    eventually "$att_tries" verify_attestation || status=1
    exit "$status"
    ;;
  visible)
    # What users run: the registry lookup only, never a local bundle.
    unset SIGNATURE_BUNDLE ATTESTATION_BUNDLE
    visible_signer="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/$WORKFLOW@${SIGNER_REF:-refs/heads/main}"
    status=0
    if ! verify_signature "$visible_signer" > /dev/null 2>&1; then
      echo "missing signature for $ref" >&2
      status=1
    fi
    if ! verify_attestation > /dev/null 2>&1; then
      echo "missing attestation for $ref" >&2
      status=1
    fi
    exit "$status"
    ;;
  *) exit 2 ;;
esac
