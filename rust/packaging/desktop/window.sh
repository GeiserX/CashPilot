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

# Fail if the GUI exits or never renders the expected text.
expect_text() {
    local attempt
    for ((attempt=1; attempt<=10; attempt++)); do
        kill -0 "$app"
        ffmpeg -nostdin -loglevel error -y -f x11grab -video_size 1200x800 -i "$DISPLAY" -frames:v 1 "$scratch/view.png"
        if tesseract "$scratch/view.png" stdout 2>/dev/null | grep -iE "$1"; then
            return
        fi
        sleep 1
    done
    echo "The Desktop window did not render $1" >&2
    tesseract "$scratch/view.png" stdout 2>/dev/null | head -40 >&2 || true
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

# Focus moves with the keyboard: $1 times Tab, then the other keys.
tab_to() {
    xdotool key --repeat "$1" --delay 90 Tab
    xdotool key --delay 200 "${@:2}"
}

# The page, an answer of Rust and the style. Without its style sheet the page has
# another background, and its text could still be read.
launch_window
expect_text 'cannot check yet whether Docker is ready'
expect_text 'needs attention'
styles="$(dirname "${BASH_SOURCE[0]}")/../../apps/desktop/frontend/src/style.css"
wanted="$(sed -nE 's/^ *--bg-primary: *#([0-9a-f]{6});.*/\1/p' "$styles")"
shown="$(ffmpeg -nostdin -loglevel error -i "$scratch/view.png" -vf format=rgb24,crop=1:1:900:480 -frames:v 1 -f rawvideo - | od -An -tx1 | tr -d ' \n')"
[[ -n "$wanted" && "$shown" == "$wanted" ]] || { echo "The page has the colour $shown, not $wanted" >&2; exit 1; }

# Settings is the sixth stop. The 17th copies the Fleet API key: Rust puts it in the
# clipboard, and the page never has it. The key is made for this scratch folder, and only
# the clipboard of the private display is read. Nothing here prints it.
tab_to 6 Return
expect_text 'use copy to get it'
tab_to 17 Return
expect_text 'key is in the clipboard'
key="$XDG_DATA_HOME/cashpilot-desktop/.fleet_api_key"
if [[ ! -s "$key" ]] || ! cmp -s <(timeout 5s xclip -selection clipboard -out) <(tr -d '\n' < "$key"); then
    echo "The clipboard does not have the Fleet API key" >&2
    exit 1
fi

# Six stops back is the language: D is Deutsch. The page changes at once.
xdotool key --repeat 6 --delay 90 shift+Tab
xdotool key d
expect_text 'einstellungen'

# A second start only asks the open window for the setup.
timeout 12s "$binary" --resume-setup
expect_text 'kann docker noch nicht einrichten'
stop_window

# Rust stored the language, so the next start has it, here with a setup to go on with.
launch_window --resume-setup
expect_text 'kann docker noch nicht einrichten'
stop_window
# Without that request it opens on the Dashboard.
launch_window
expect_text 'wie dieser computer laufen soll'
