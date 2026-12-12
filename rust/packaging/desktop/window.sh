#!/usr/bin/env bash
# Run only inside a disposable D-Bus session and Xvfb display on hosted Linux.
set -euo pipefail
: "${RUNNER_TEMP:?}" "${DISPLAY:?}" "${DBUS_SESSION_BUS_ADDRESS:?}"
binary="$(realpath "${1:?pass the packaged Desktop executable}")"
scratch="$(mktemp -d "$RUNNER_TEMP/cashpilot-window.XXXXXXXX")"
export HOME="$scratch" XDG_CONFIG_HOME="$scratch/config" XDG_DATA_HOME="$scratch/data"
export XDG_CACHE_HOME="$scratch/cache" LANG=C.UTF-8
export GDK_BACKEND=x11 GTK_THEME=Adwaita:dark LIBGL_ALWAYS_SOFTWARE=1
export WEBKIT_DISABLE_DMABUF_RENDERER=1
app=
stop_window() {
    if [[ -n "$app" ]]; then
        kill "$app" 2>/dev/null || true
        wait "$app" || true
        app=
    fi
}
cleanup() {
    stop_window
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP TERM INT

# Fail if the GUI exits or never renders the expected localized heading.
expect_text() {
    local attempt image
    for ((attempt=1; attempt<=10; attempt++)); do
        kill -0 "$app"
        ffmpeg -nostdin -loglevel error -y -f x11grab -video_size 1200x800 -i "$DISPLAY" -frames:v 1 "$scratch/view.png"
        image="$scratch/view.png"
        if [[ "${2:-3}" == 6 ]]; then
            # At native size the small zero in the chart can read as an at sign.
            # Enlarge the pixels before OCR, retaining the exact numeric assertion.
            ffmpeg -nostdin -loglevel error -y -i "$image" -vf scale=iw*2:ih*2:flags=lanczos -frames:v 1 "$scratch/detail.png"
            image="$scratch/detail.png"
        fi
        if tesseract "$image" stdout --psm "${2:-3}" 2>/dev/null | grep -iE "$1"; then
            return
        fi
        sleep 1
    done
    echo "The Desktop window did not render $1" >&2
    tesseract "$image" stdout --psm "${2:-3}" 2>/dev/null | grep -iE 'settings|account|committed|USD|setup|review|earned|Jan' >&2 || true
    return 1
}
launch_window() {
    "$binary" "$@" &
    app=$!
    local window
    window="$(timeout 20s xdotool search --sync --onlyvisible --all --pid "$app" --name CashPilot | head -1)"
    xdotool windowfocus "$window"
    xdotool mousemove 1199 799
}

launch_window
expect_text 'packetstream|grass'
# Settings is the sixth tab. Page navigation moves focus into cp-screen,
# where the first control opens the local owner review.
# A rendered report requires a successful round trip to the native store.
xdotool key --repeat 6 --delay 90 Tab
xdotool key Return
expect_text 'synthetic account review'
xdotool key Tab
xdotool key Return
expect_text 'committed history'
# shellcheck source=rust/packaging/desktop/review.sh
source "$(dirname "${BASH_SOURCE[0]}")/review.sh"
timeout 12s "$binary" --resume-setup
expect_text 'pick services|add services'
stop_window
launch_window --resume-setup
expect_text 'pick services|add services'
stop_window

# Open the native dashboard with a fresh focus order. The seven navigation
# buttons and Refresh precede the single tab stop for the selected day.
launch_window
expect_text 'packetstream|grass'
xdotool key --repeat 9 --delay 90 Tab
xdotool key ctrl+End
expect_text 'earned per day'
# Only January 1 has a zero immediately before the selected January 2 gain.
# It is not one of the printed axis ticks.
xdotool key Left
expect_text 'Jan[[:space:]]*[0O][1Il][[:space:]]+.*USD' 6
xdotool key Right
expect_text 'Jan[[:space:]]*[0O]2[[:space:]]+6[.,]25[[:space:]]*USD' 6

# The monospace zero has a center dot that OCR repeatedly reads as @.
# Check the exact text WebKit exposes to a user copying the visible chart.
# Only use the private Xvfb clipboard created by this hosted test.
[[ ${GITHUB_ACTIONS:-} == true && ${RUNNER_ENVIRONMENT:-} == github-hosted ]]
xdotool key Left
expect_text 'Jan[[:space:]]*[0O][1Il][[:space:]]+.*USD' 6
xdotool key --delay 120 ctrl+a ctrl+c
timeout 5s xclip -selection clipboard -out | tr -s '[:space:]' ' ' | grep -Fo 'Jan 01 0.00 USD'
