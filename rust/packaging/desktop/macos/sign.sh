#!/usr/bin/env bash
# Sign, notarize and staple the packed macOS application, or check one that is.
#
#   packaging/desktop/macos/sign.sh sign   CashPilot-Desktop-darwin-ARCH.zip OUT_DIR X.Y.Z
#   packaging/desktop/macos/sign.sh verify CashPilot-Desktop-darwin-ARCH.zip X.Y.Z
#
# "sign" runs only in CI and reads five APPLE_* values from the environment. It packs a new
# ZIP of the same name, runs "verify" on it, and only then puts it in OUT_DIR.
# "verify" needs no credentials and changes nothing.
set -euo pipefail

APP=cashpilot-desktop.app
# The identity of every signed release so far. The keychain items of an earlier Desktop
# version trust this pair, so another one would lock 4.0 out of the keys it takes over.
IDENTIFIER=com.wails.cashpilot-desktop
TEAM=624WUVM8B4

fail() { echo "::error::$*" >&2; exit 1; }

unpack() {
	ditto -x -k "$1" "$2"
	[ "$(ls -A "$2")" = "$APP" ] || fail "$(basename "$1") must hold only $APP"
}

plist() { plutil -extract "$2" raw -o - "$1/Contents/Info.plist"; }

verify() {
	local archive=$1 version=$2 folder app arch details
	case "$(basename "$archive")" in
	CashPilot-Desktop-darwin-arm64.zip) arch=arm64 ;;
	CashPilot-Desktop-darwin-amd64.zip) arch=x86_64 ;;
	*) fail "$(basename "$archive") is not a macOS file of a release" ;;
	esac
	folder=$(mktemp -d "$scratch/verify.XXXXXX")
	unpack "$archive" "$folder"
	app="$folder/$APP"
	[ "$(plist "$app" CFBundleShortVersionString)" = "$version" ] || fail "the application is not version $version"
	[ "$(lipo -archs "$app/Contents/MacOS/CashPilot Desktop")" = "$arch" ] || fail "the application is not built for $arch only"
	codesign --verify --deep --strict --verbose=2 "$app" || fail "the signature is not valid"
	codesign --verify -R="identifier \"$IDENTIFIER\" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = \"$TEAM\"" "$app" ||
		fail "the application is not signed as $IDENTIFIER with a Developer ID of team $TEAM"
	details=$(codesign -dvv "$app" 2>&1)
	grep -qE '^CodeDirectory .*flags=0x[0-9a-f]+\(([a-z-]+,)*runtime(,[a-z-]+)*\)' <<< "$details" || fail "the hardened runtime is off"
	grep -q '^Timestamp=' <<< "$details" || fail "the signature has no secure timestamp"
	xcrun stapler validate "$app" || fail "no notarization ticket is stapled"
	spctl --assess --type execute --verbose=2 "$app" || fail "Gatekeeper refuses the application"
	echo "$(basename "$archive"): version $version, $arch, signed by $TEAM, notarized and stapled"
}

# Set `keychain` to a new keychain that holds only the certificate of the environment.
import_certificate() {
	local password name listed list=()
	# It changes the keychain search list of the user.
	[ "${CI:-}" = true ] || fail "import a certificate on a disposable CI runner only"
	keychain="$scratch/signing.keychain-db"
	password=$(openssl rand -hex 16)
	security create-keychain -p "$password" "$keychain"
	security set-keychain-settings -lut 7200 "$keychain"
	security unlock-keychain -p "$password" "$keychain"
	(umask 077; base64 --decode <<< "$APPLE_CERTIFICATE" > "$scratch/certificate.p12")
	security import "$scratch/certificate.p12" -k "$keychain" -P "$APPLE_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
	rm "$scratch/certificate.p12"
	unset APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD
	security set-key-partition-list -S apple-tool:,apple: -s -k "$password" "$keychain" > /dev/null
	# codesign finds the certificate chain through the search list. The list the runner had
	# stays in it, and deleting the keychain at the end takes this entry out again.
	listed=$(security list-keychains -d user)
	while IFS= read -r name; do
		if [ -n "$name" ]; then list+=("$name"); fi
	done < <(sed -E 's/^ *"(.*)"$/\1/' <<< "$listed")
	security list-keychains -d user -s "$keychain" ${list[@]+"${list[@]}"}
}

sign() {
	local archive=$1 out=$2 version=$3 name file app identity answer id keychain submitted=true notary
	file=$(basename "$archive")
	[ ! -e "$out/$file" ] || fail "$out already has $file"
	for name in APPLE_CERTIFICATE APPLE_CERTIFICATE_PASSWORD APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID; do
		[ -n "${!name:-}" ] || fail "$name is not set, and a release never ships an unsigned macOS application"
	done
	[ "$APPLE_TEAM_ID" = "$TEAM" ] || fail "APPLE_TEAM_ID is not $TEAM"
	notary=(--apple-id "$APPLE_ID" --password "$APPLE_PASSWORD" --team-id "$TEAM")
	unset APPLE_ID APPLE_PASSWORD APPLE_TEAM_ID
	import_certificate
	mkdir "$scratch/app" "$scratch/final"
	unpack "$archive" "$scratch/app"
	app="$scratch/app/$APP"

	# By its SHA-1: codesign can miss a certificate whose name has an accent, as ours has.
	identity=$(security find-identity -v -p codesigning "$keychain" | sed -nE "s/^ *[0-9]+\) ([0-9A-F]{40}) \"Developer ID Application: .*\($TEAM\)\"\$/\1/p" | head -1)
	[ -n "$identity" ] || fail "no valid Developer ID Application identity of team $TEAM"
	codesign --force --options runtime --timestamp --keychain "$keychain" --sign "$identity" "$app"

	ditto -c -k --norsrc --keepParent "$app" "$scratch/notarize.zip"
	# Both must hold: the command succeeds, and its whole answer is one object that says Accepted.
	answer=$(xcrun notarytool submit "$scratch/notarize.zip" "${notary[@]}" --wait --timeout 45m --output-format json) || submitted=false
	echo "$answer"
	if [ "$submitted" = false ] || ! jq -es 'length == 1 and .[0].status == "Accepted"' <<< "$answer" > /dev/null; then
		id=$(jq -r '.id // empty' <<< "$answer" | head -1) || true
		if [ -n "$id" ]; then xcrun notarytool log "$id" "${notary[@]}" >&2 || true; fi
		fail "Apple did not accept the application"
	fi
	xcrun stapler staple "$app"

	ditto -c -k --norsrc --keepParent "$app" "$scratch/final/$file"
	verify "$scratch/final/$file" "$version"
	mv "$scratch/final/$file" "$out/"
}

scratch=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/cashpilot-sign.XXXXXX")
cleanup() {
	if [ -e "$scratch/signing.keychain-db" ]; then security delete-keychain "$scratch/signing.keychain-db" || echo "::warning::the signing keychain was not deleted" >&2; fi
	rm -rf -- "$scratch"
}
trap cleanup EXIT

case "${1:-}:$#" in
sign:4) sign "$2" "$3" "$4" ;;
verify:3) verify "$2" "$3" ;;
*) echo "usage: $0 sign ZIP OUT_DIR X.Y.Z | verify ZIP X.Y.Z" >&2; exit 2 ;;
esac
