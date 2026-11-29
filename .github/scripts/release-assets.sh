#!/usr/bin/env bash
# The compose files a release ships as assets, and their SHA256SUMS.
#
#   release-assets.sh render <tag> <dir>   write the three compose files, pinned
#                                          to the tag's MAJOR.MINOR series as main
#                                          pins them after the release, and SHA256SUMS
#   release-assets.sh check <dir>          SHA256SUMS must match every file, and a
#                                          tampered copy must not
#
# A user installs with the same check: download a file and SHA256SUMS from
# releases/latest, then `sha256sum --ignore-missing -c SHA256SUMS`.
set -euo pipefail

FILES=(docker-compose.yml docker-compose.fleet.yml docker-compose.worker.yml)

render() {
	local tag=$1 dir=$2 series
	series=${tag#v}
	series=${series%.*} # v3.2.1 -> 3.2
	[[ "$series" =~ ^[0-9]+\.[0-9]+$ ]] || { echo "::error::cannot read a MAJOR.MINOR series from '$tag'"; exit 1; }
	mkdir -p "$dir"
	for f in "${FILES[@]}"; do
		sed -E "s|(drumsergio/cashpilot(-worker)?):[0-9]+\.[0-9]+|\1:$series|g" "$f" > "$dir/$f"
		# The same rule the release applies to main: every pin on the series.
		if grep -ohE 'drumsergio/cashpilot(-worker)?:[0-9]+\.[0-9]+' "$dir/$f" | cut -d: -f2 | grep -vqx "$series"; then
			echo "::error::$f has a cashpilot pin that is not on $series"; exit 1
		fi
	done
	(cd "$dir" && sha256sum "${FILES[@]}" > SHA256SUMS)
	cat "$dir/SHA256SUMS"
}

check() {
	local dir=$1 tmp
	(cd "$dir" && sha256sum -c SHA256SUMS)
	tmp=$(mktemp -d)
	cp "$dir/SHA256SUMS" "$dir/docker-compose.yml" "$tmp/"
	printf '\n# tampered\n' >> "$tmp/docker-compose.yml"
	if (cd "$tmp" && sha256sum --ignore-missing -c SHA256SUMS) > /dev/null 2>&1; then
		echo "::error::SHA256SUMS accepted a tampered docker-compose.yml, so the check proves nothing"
		rm -rf "$tmp"; exit 1
	fi
	rm -rf "$tmp"
	echo "SHA256SUMS matches every file and refuses a tampered one"
}

case "${1:-}" in
render) render "$2" "$3" ;;
check) check "$2" ;;
*) echo "usage: $0 render <tag> <dir> | check <dir>" >&2; exit 2 ;;
esac
