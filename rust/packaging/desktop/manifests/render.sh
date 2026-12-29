#!/usr/bin/env bash
# Fill the package templates for a published CashPilotClub release.
#
#   packaging/desktop/manifests/render.sh vX.Y.Z [OUT]
#
# Only the Homebrew cask, which is macOS-only: a release's Windows files are published, but there
# is no Windows package and nothing goes to the AUR or to winget. Downloads the two macOS files,
# checks each against the release's CashPilot-Desktop-SHA256SUMS and that the application is
# inside, then writes the filled cask to OUT (default: a new folder under /tmp). The templates
# next to this script are never rewritten, so a placeholder or an all-zero checksum cannot end up
# committed.
#
# This checks the two macOS files against the checksums and their layout only; it does not
# re-establish the build or its provenance. So it can render a cask even when the publishing run
# refused the release. Only the cask from the publishing run's artifact is approved for the tap; a
# cask rendered here by hand is for inspection, not delivery.
#
#   DESKTOP_RENDER_CHECKED=/path/to/files packaging/desktop/manifests/render.sh vX.Y.Z [OUT]
#
# takes these files from a folder instead: the release workflow has downloaded and checked
# them there, and a second download could be something else.
#
# Dry run of all three package managers, before a release exists:
#
#   DESKTOP_RENDER_ASSETS=/path/to/assets packaging/desktop/manifests/render.sh vX.Y.Z
#
# reads all eight assets, CashPilot-Desktop-SHA256SUMS and icon.png from that folder
# instead of GitHub.
set -euo pipefail

tag="${1:-}"
if [[ ! "$tag" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)$ ]]; then
  echo "usage: $0 vX.Y.Z [OUT]" >&2
  exit 2
fi
ver="${BASH_REMATCH[1]}"

here="$(cd "$(dirname "$0")" && pwd)"
repo="GeiserX/CashPilot"
base="https://github.com/$repo/releases/download/$tag"
out="${2:-$(mktemp -d "${TMPDIR:-/tmp}/cashpilot-manifests.XXXXXX")}"
mkdir -p "$out"
# Rendering never rewrites a template: OUT must not be the templates folder.
if [ "$(cd "$out" && pwd -P)" = "$(cd "$here" && pwd -P)" ]; then
  echo "OUT $out is the templates folder; rendering there would overwrite the templates" >&2
  exit 2
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

local_assets="${DESKTOP_RENDER_ASSETS:-}"
if [ -n "$local_assets" ]; then
  echo "LOCAL ASSETS from $local_assets: a dry run, not $tag as published. Do not publish what this writes." >&2
fi

from="${local_assets:-${DESKTOP_RENDER_CHECKED:-}}"

# fetch NAME DEST: the release asset NAME (or the icon, NAME icon.png) into $tmp/DEST.
fetch() {
  if [ -n "$from" ]; then
    cp "$from/$1" "$tmp/$2" 2>/dev/null \
      || { echo "$1 is not in $from" >&2; exit 1; }
    return
  fi
  local url="$base/$1"
  if [ "$1" = icon.png ]; then url="https://raw.githubusercontent.com/$repo/$tag/rust/apps/desktop/icons/icon.png"; fi
  curl -fsSL --retry 3 -o "$tmp/$2" "$url" \
    || { echo "$tag has no $1. The packages need every one of these files." >&2; exit 1; }
}

pairs=(CashPilot-Desktop-darwin-arm64.zip:mac.zip CashPilot-Desktop-darwin-amd64.zip:mac-intel.zip)
if [ -n "$local_assets" ]; then
  # winget installs the NSIS setup (InstallerType nullsoft), not the portable exe.
  pairs+=(CashPilot-Desktop-linux-amd64.tar.gz:linux.tar.gz CashPilot-Desktop-linux-arm64.tar.gz:linux-arm.tar.gz
          CashPilot-Desktop-windows-amd64-setup.exe:windows-setup.exe
          CashPilot-Desktop-windows-arm64-setup.exe:windows-arm-setup.exe)
  fetch icon.png icon.png
fi

# Each installed asset must be the file the release built and listed in its checksums.
sums=CashPilot-Desktop-SHA256SUMS
fetch "$sums" sums
for pair in "${pairs[@]}"; do
  name="${pair%%:*}"
  fetch "$name" "${pair#*:}"
  want="$(awk -v n="$name" '{f=$2; sub(/^\*/, "", f)} f == n {print tolower($1); exit}' "$tmp/sums")"
  [ -n "$want" ] || { echo "$name is not in $sums" >&2; exit 1; }
  got="$(sha256 "$tmp/${pair#*:}")"
  [ "$got" = "$want" ] || { echo "$name sha256 $got != $sums $want" >&2; exit 1; }
done

# The cask installs "cashpilot-desktop.app" and the PKGBUILD installs the file
# "CashPilot Desktop"; refuse to render if a release renamed either. (Listings go
# through a variable: `grep -q` on a pipe can SIGPIPE the lister under pipefail.)
for zip in mac.zip mac-intel.zip; do
  mac_list="$(unzip -Z1 "$tmp/$zip")"
  grep -qx 'cashpilot-desktop.app/' <<<"$mac_list" \
    || { echo "darwin zip $zip has no cashpilot-desktop.app/ at its root" >&2; exit 1; }
done
for tarball in ${local_assets:+linux.tar.gz linux-arm.tar.gz}; do
  linux_list="$(tar -tzf "$tmp/$tarball")"
  grep -qx 'CashPilot Desktop' <<<"$linux_list" \
    || { echo "linux tarball $tarball has no 'CashPilot Desktop' file" >&2; exit 1; }
done

mac_sha="$(sha256 "$tmp/mac.zip")"
mac_intel_sha="$(sha256 "$tmp/mac-intel.zip")"
shas=("$mac_sha" "$mac_intel_sha")
linux_sha="" linux_arm_sha="" win_sha="" win_arm_sha="" icon_sha="" desktop_sha=""
if [ -n "$local_assets" ]; then
  linux_sha="$(sha256 "$tmp/linux.tar.gz")"
  linux_arm_sha="$(sha256 "$tmp/linux-arm.tar.gz")"
  win_sha="$(sha256 "$tmp/windows-setup.exe" | tr 'a-f' 'A-F')"
  win_arm_sha="$(sha256 "$tmp/windows-arm-setup.exe" | tr 'a-f' 'A-F')"
  icon_sha="$(sha256 "$tmp/icon.png")"
  desktop_sha="$(sha256 "$here/aur/cashpilot-desktop.desktop")"
  shas+=("$linux_sha" "$linux_arm_sha" "$win_sha" "$win_arm_sha" "$icon_sha" "$desktop_sha")
fi

# The all-zero placeholder must never ship: Homebrew would refuse every download.
zero="0000000000000000000000000000000000000000000000000000000000000000"
for sha in "${shas[@]}"; do
  [[ "$sha" =~ ^[0-9a-fA-F]{64}$ ]] || { echo "a checksum is not 64 hex digits; refusing to write it" >&2; exit 1; }
  [ "$sha" != "$zero" ] || { echo "a checksum came out as all zeros; refusing to write it" >&2; exit 1; }
done

# fill SRC DEST: copy a template with every placeholder replaced; refuse a leftover.
fill() {
  mkdir -p "$(dirname "$2")"
  # The redirection below truncates DEST before perl reads SRC: never the same file.
  if [ -e "$2" ] && [ "$1" -ef "$2" ]; then
    echo "$2 is the template $1; refusing to overwrite it" >&2
    exit 1
  fi
  V="$ver" A="$mac_sha" I="$mac_intel_sha" L="$linux_sha" LA="$linux_arm_sha" W="$win_sha" WA="$win_arm_sha" \
    P="$icon_sha" D="$desktop_sha" perl -pe '
    s/\@VERSION\@/$ENV{V}/g; s/\@SHA_DARWIN_ARM64\@/$ENV{A}/g; s/\@SHA_DARWIN_AMD64\@/$ENV{I}/g;
    s/\@SHA_LINUX_AMD64\@/$ENV{L}/g; s/\@SHA_LINUX_ARM64\@/$ENV{LA}/g;
    s/\@SHA_WINDOWS_AMD64_SETUP\@/$ENV{W}/g; s/\@SHA_WINDOWS_ARM64_SETUP\@/$ENV{WA}/g;
    s/\@SHA_ICON\@/$ENV{P}/g; s/\@SHA_DESKTOP_ENTRY\@/$ENV{D}/g;
  ' "$1" > "$2"
  if grep -n '@[A-Z_0-9]*@' "$2" >&2; then echo "$2 still has a placeholder" >&2; exit 1; fi
}

fill "$here/homebrew/cashpilotclub.rb" "$out/homebrew/cashpilotclub.rb"
if [ -z "$local_assets" ]; then
  echo "Rendered the Homebrew cask of $tag into $out/homebrew:"
  echo "  darwin-arm64.zip        $mac_sha"
  echo "  darwin-amd64.zip        $mac_intel_sha"
  exit
fi
fill "$here/aur/PKGBUILD" "$out/aur/cashpilot-desktop-bin/PKGBUILD"
cp "$here/aur/cashpilot-desktop.desktop" "$out/aur/cashpilot-desktop-bin/"
for f in "$here"/winget/*.yaml; do
  fill "$f" "$out/winget/GeiserX.CashPilotDesktop/$ver/$(basename "$f")"
done

# AUR .SRCINFO, in the layout `makepkg --printsrcinfo` writes, read from the PKGBUILD.
(
  cd "$out/aur/cashpilot-desktop-bin"
  # shellcheck disable=SC1091
  source ./PKGBUILD
  {
    printf 'pkgbase = %s\n' "$pkgname"
    printf '\tpkgdesc = %s\n' "$pkgdesc"
    printf '\tpkgver = %s\n' "$pkgver"
    printf '\tpkgrel = %s\n' "$pkgrel"
    printf '\turl = %s\n' "$url"
    for v in "${arch[@]}"; do printf '\tarch = %s\n' "$v"; done
    for v in "${license[@]}"; do printf '\tlicense = %s\n' "$v"; done
    for v in "${depends[@]}"; do printf '\tdepends = %s\n' "$v"; done
    for v in "${optdepends[@]}"; do printf '\toptdepends = %s\n' "$v"; done
    for v in "${provides[@]}"; do printf '\tprovides = %s\n' "$v"; done
    for v in "${conflicts[@]}"; do printf '\tconflicts = %s\n' "$v"; done
    for v in "${options[@]}"; do printf '\toptions = %s\n' "$v"; done
    for v in "${source[@]}"; do printf '\tsource = %s\n' "$v"; done
    for v in "${sha256sums[@]}"; do printf '\tsha256sums = %s\n' "$v"; done
    for v in "${source_x86_64[@]}"; do printf '\tsource_x86_64 = %s\n' "$v"; done
    for v in "${sha256sums_x86_64[@]}"; do printf '\tsha256sums_x86_64 = %s\n' "$v"; done
    for v in "${source_aarch64[@]}"; do printf '\tsource_aarch64 = %s\n' "$v"; done
    for v in "${sha256sums_aarch64[@]}"; do printf '\tsha256sums_aarch64 = %s\n' "$v"; done
    printf '\npkgname = %s\n' "$pkgname"
  } > .SRCINFO
)

echo "Rendered $tag into $out:"
echo "  darwin-arm64.zip        $mac_sha"
echo "  darwin-amd64.zip        $mac_intel_sha"
echo "  linux-amd64.tar.gz      $linux_sha"
echo "  linux-arm64.tar.gz      $linux_arm_sha"
echo "  windows-amd64-setup.exe $win_sha"
echo "  windows-arm64-setup.exe $win_arm_sha"
echo "  icon.png                $icon_sha"
