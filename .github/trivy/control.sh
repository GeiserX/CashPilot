#!/usr/bin/env bash
# The gate must be able to fail. The fixture lists log4j-core 2.14.1, which has
# a fixed CRITICAL (CVE-2021-44228). Scanned with the gate's own flags, it must
# report it. Its own exit code (5) keeps a finding apart from a Trivy error,
# which exits 1. Anything else means the scanner or its database finds
# nothing, so a green image scan after it would prove nothing.
set -uo pipefail
fixture="$(dirname "$0")/critical-control.cdx.json"
out=$(trivy sbom --severity CRITICAL --ignore-unfixed --exit-code 5 "$fixture")
status=$?
echo "$out"
if [ "$status" -eq 5 ] && grep -q CVE-2021-44228 <<<"$out"; then
	echo "control: the fixture failed the gate, as it must"
	exit 0
fi
echo "::error::the control fixture did not fail the gate (exit $status), so this scan cannot be trusted"
exit 1
