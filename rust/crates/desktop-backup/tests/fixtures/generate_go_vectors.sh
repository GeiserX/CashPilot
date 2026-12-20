#!/usr/bin/env bash
# Regenerate go_vectors.json and go_cpbackup_vectors.json from the Go reference
# (CashPilot-Desktop 9aeb83bc). The generators join their Go packages through
# `go test -overlay`, so the Go tree stays untouched.
#   usage: generate_go_vectors.sh /path/to/CashPilot-Desktop
set -euo pipefail
go_tree=$(cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
overlay=$(mktemp)
trap 'rm -f "$overlay"' EXIT
cat >"$overlay" <<JSON
{"Replace": {
 "$go_tree/internal/statebackup/b19h_vectors_test.go": "$here/go/statebackup_vectors_test.go",
 "$go_tree/cmd/cpbackup/b19h_vectors_test.go": "$here/go/cpbackup_vectors_test.go"
}}
JSON
cd "$go_tree"
B19H_VECTORS_OUT="$here/go_vectors.json" \
  go test -count=1 -overlay "$overlay" -run '^TestB19hVectors$' ./internal/statebackup
B19H_VECTORS_IN="$here/go_vectors.json" B19H_CPBACKUP_OUT="$here/go_cpbackup_vectors.json" \
  go test -count=1 -overlay "$overlay" -run '^TestB19hCpbackupVectors$' ./cmd/cpbackup
