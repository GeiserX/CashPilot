#!/usr/bin/env bash
# Open the packed application on a bare Debian that has only the packages README.md names.
#
#   packaging/desktop/linux/debian.sh CashPilot-Desktop-linux-ARCH.tar.gz
#
# It installs packages as root, so it is for a disposable CI container.
set -euo pipefail
[ "${CI:-}" = true ] || { echo "run it in a disposable CI container only" >&2; exit 2; }
archive=${1:?pass the packed application}
here=$(cd "$(dirname "$0")" && pwd)
export DEBIAN_FRONTEND=noninteractive

apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates libwebkit2gtk-4.1-0 libayatana-appindicator3-1 > /dev/null
folder=$(mktemp -d)
trap 'rm -rf -- "$folder"' EXIT
tar -xzf "$archive" -C "$folder"
binary="$folder/CashPilot Desktop"
libraries=$(ldd "$binary" 2>&1) || { echo "$libraries" >&2; exit 1; }
if grep -E "not found" <<< "$libraries"; then echo "::error::a library is missing" >&2; exit 1; fi
# The tray library is opened by name at run time, so ldd does not list it.
grep -qF libayatana-appindicator3.so.1 <<< "$(ldconfig -p)" || { echo "::error::no tray library" >&2; exit 1; }
code=0
"$binary" --resume-setup=bad || code=$?
[ "$code" = 2 ] || { echo "::error::the launch guard ended with exit code $code, expected 2" >&2; exit 1; }

# A display, which a user's desktop has already, and the tools that look at the window.
apt-get install -y -qq --no-install-recommends xvfb xauth dbus-x11 xdotool ffmpeg tesseract-ocr > /dev/null
. /etc/os-release
versions=$(dpkg-query -W -f '${Package} ${Version}  ' libc6 libwebkit2gtk-4.1-0 libayatana-appindicator3-1)
echo "$PRETTY_NAME $(dpkg --print-architecture), page size $(getconf PAGESIZE): $versions"
log="$folder/log"
dbus-run-session -- xvfb-run -a -s "-screen 0 1200x800x24" bash "$here/../open.sh" "$archive" 2>&1 | tee "$log"
# Without ca-certificates the application opens, but it cannot make a secure connection.
if grep -F "builder error" "$log"; then echo "::error::the application cannot use TLS" >&2; exit 1; fi
