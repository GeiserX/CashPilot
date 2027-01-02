#!/bin/sh
# Runs Chrome on a display that only a private Unix socket reaches. No TCP port, no debugging
# port, and Chrome's own sandbox stays on: never add --no-sandbox here.
set -eu
umask 077

PROFILE=/data/profile
CACHE=/tmp/browser-cache
SOCKET=/run/cashpilot/vnc/display.sock
# A busy machine can take far longer than a few seconds to start the display.
DISPLAY_WAIT=60
export DISPLAY=:99

say() { echo "cashpilot-browser: $*" >&2; }

# A container that was killed leaves these behind, and Chrome then refuses to start.
rm -f "$PROFILE/SingletonLock" "$PROFILE/SingletonCookie" "$PROFILE/SingletonSocket" "$SOCKET"

XVNC=''
OPENBOX=''
CHROME=''
stop() {
    trap '' TERM INT
    # Chrome first, and wait for it: it writes the profile while it ends.
    if [ -n "$CHROME" ]; then
        kill "$CHROME" 2>/dev/null || true
        wait "$CHROME" 2>/dev/null || true
    fi
    for pid in $OPENBOX $XVNC; do kill "$pid" 2>/dev/null || true; done
    exit "$1"
}
trap 'stop 0' TERM INT

# The clipboard stays inside the container in both directions.
Xvnc "$DISPLAY" -geometry 1280x800 -depth 24 \
    -rfbport -1 -rfbunixpath "$SOCKET" -rfbunixmode 0600 -nolisten tcp \
    -SecurityTypes None -AlwaysShared \
    -SendCutText=0 -AcceptCutText=0 -SendPrimary=0 -SetPrimary=0 &
XVNC=$!

waited=0
while [ ! -S "$SOCKET" ]; do
    kill -0 "$XVNC" 2>/dev/null || { say "the display ended before it was ready"; stop 1; }
    [ "$waited" -lt $((DISPLAY_WAIT * 5)) ] || { say "the display was not ready after $DISPLAY_WAIT s"; stop 1; }
    waited=$((waited + 1))
    sleep 0.2
done

xset s off -dpms 2>/dev/null || true
openbox --config-file /etc/cashpilot/openbox-rc.xml &
OPENBOX=$!

# Throttling is off, so extensions keep working with no viewer. The basic password store keeps
# sign-ins readable after the image is replaced.
set -- --user-data-dir="$PROFILE" --disk-cache-dir="$CACHE" --password-store=basic \
    --no-first-run --no-default-browser-check \
    --disable-background-timer-throttling --disable-backgrounding-occluded-windows \
    --disable-renderer-backgrounding --window-size=1280,800
[ -z "${START_URL:-}" ] || set -- "$@" -- "$START_URL"

# Closing the last window ends Chrome. Start it again, unless it cannot stay up.
quick=0
while kill -0 "$XVNC" 2>/dev/null; do
    started=$(date +%s)
    google-chrome-stable "$@" &
    CHROME=$!
    code=0
    wait "$CHROME" || code=$?
    CHROME=''
    if [ $(($(date +%s) - started)) -lt 10 ]; then quick=$((quick + 1)); else quick=0; fi
    [ "$quick" -lt 5 ] || { say "Chrome ended 5 times in a row within 10 s, last with code $code"; stop 1; }
    say "Chrome ended with code $code, starting it again"
    sleep 1
done
say "the display ended"
stop 1
