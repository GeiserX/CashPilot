#!/usr/bin/env bash
# Read the common raw CASHPILOT_VERSION across the runnable image configs.
set -euo pipefail
script_dir=$(dirname "${BASH_SOURCE[0]}")
ref=$1

config=$("$script_dir/read-tag.sh" "$ref" '{{json .Image}}' version)
if [[ -z "$config" ]]; then
	exit 0
fi
# Validate each platform before command substitution can change a raw value.
if ! version=$(jq -er '
	def version:
		[.config.Env[] | select(startswith("CASHPILOT_VERSION=")) | ltrimstr("CASHPILOT_VERSION=")]
		| if length == 1 and (.[0] | length > 0 and (test("[^0-9A-Za-z.+-]") | not))
		  then .[0] else error("invalid CASHPILOT_VERSION") end;
	if has("config") then [.] else [.[]] end
	| map(version) | unique | select(length == 1) | .[0]' <<< "$config"); then
	echo "::error::Could not read the version from $ref" >&2
	exit 1
fi
printf '%s\n' "$version"
