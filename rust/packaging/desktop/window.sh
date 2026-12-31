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
step='started'
stop_window() {
    if [[ -n "$app" ]]; then
        # The whole process group: the application starts helpers of its own.
        kill -TERM -- "-$app" 2>/dev/null || true
        local second
        for ((second=0; second<10; second++)); do
            kill -0 -- "-$app" 2>/dev/null || break
            sleep 1
        done
        kill -KILL -- "-$app" 2>/dev/null || true
        wait "$app" 2>/dev/null || true
        app=
    fi
}
cleanup() {
    local status=$?
    # Also for a time limit from outside and for a command that fails without a word.
    ((status == 0)) || echo "The window check ended with $status while it $step" >&2
    stop_window
    rm -rf -- "$scratch"
}
trap cleanup EXIT
trap 'exit 1' HUP TERM INT

# Fail if the GUI exits or never renders the text $1, on a page without the text $2. Blanks do
# not count, because Tesseract also puts one into the middle of a word. After the lines comes
# the whole page as one line, because a longer note breaks its lines at other words.
expect_text() {
    local attempt text
    step="looked for the text: $1"
    for ((attempt=1; attempt<=10; attempt++)); do
        kill -0 "$app"
        ffmpeg -nostdin -loglevel error -y -f x11grab -video_size 1200x800 -i "$DISPLAY" -frames:v 1 "$scratch/view.png"
        text="$(tesseract "$scratch/view.png" stdout 2>/dev/null | tr -d ' ')" || text=
        text+=$'\n'"$(tr -d '\n' <<< "$text")"
        if [[ -z "${2:-}" ]] || ! grep -qiE "${2// /}" <<< "$text"; then
            if grep -m1 -oiE "${1// /}" <<< "$text"; then return; fi
        fi
        sleep 1
    done
    echo "The Desktop window did not render $1" >&2
    tesseract "$scratch/view.png" stdout 2>/dev/null | head -40 >&2 || true
    return 1
}
launch_window() {
    step="waited for the window: ${*:-no arguments}"
    set -m # Gives the application a process group of its own.
    "$binary" "$@" &
    app=$!
    set +m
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

# The page, an answer of Rust and the style. Every text here is there with and without a
# working Docker (tests/test_desktop_screens.py).
launch_window
expect_text 'welcome to cashpilotclub'
bash "$(dirname "${BASH_SOURCE[0]}")/linux/page.sh" "$scratch/view.png"
# A new folder is asked how this computer will run. The page has one button.
tab_to 1 Return
expect_text 'how will this computer run'
stop_window

# Whoever has answered gets the Dashboard.
config="$XDG_DATA_HOME/cashpilot-desktop/config.json"
[[ -s "$config" ]] || echo '{}' > "$config"
jq '.firstRunComplete = true | .mode = "lead"' "$config" > "$scratch/answered.json"
cp "$scratch/answered.json" "$config"
launch_window
expect_text 'needs attention'

# Settings is the sixth stop. The 19th there copies the Fleet API key: Rust puts it in the
# clipboard, and the page never has it. It is below the first screen, so the page has to
# follow the keyboard. Three stops further and back, because the page scrolls only as far as
# it must: at the edge of the window the text could not be read. The key is made for this
# scratch folder, and only the clipboard of the private display is read. Nothing here prints it.
tab_to 6 Return
expect_text 'how this computer runs'
tab_to 22 shift+Tab shift+Tab shift+Tab
expect_text 'use copy to get it'
xdotool key Return
expect_text 'key is in the clipboard'
key="$XDG_DATA_HOME/cashpilot-desktop/.fleet_api_key"
if [[ ! -s "$key" ]] || ! cmp -s <(timeout 5s xclip -selection clipboard -out) <(tr -d '\n' < "$key"); then
    echo "The clipboard does not have the Fleet API key" >&2
    exit 1
fi

# Eight stops back is the language: D is Deutsch. The page changes at once.
xdotool key --repeat 8 --delay 90 shift+Tab
xdotool key d
expect_text 'einstellungen'

# A second start only asks the open window for the setup, which is the Runtime page. A card
# of Settings has the same title, with a line that the page does not have.
timeout 12s "$binary" --resume-setup
expect_text '^laufzeitumgebung$' 'womit die apps auf diesem computer laufen'
stop_window

# Rust stored the language, so the next start has it, here with a setup to go on with.
launch_window --resume-setup
expect_text '^laufzeitumgebung$' 'womit die apps auf diesem computer laufen'
stop_window
# Without that request it opens on the Dashboard.
launch_window
expect_text 'braucht aufmerksamkeit'
stop_window

# The settings of an earlier version: the start copies and updates them before the page
# opens. Background earning starts another copy of this version, and the page has the
# note about it. No service manager gets the unit: it is only a file in this scratch home.
export HOME="$scratch/earlier"
unset XDG_CONFIG_HOME XDG_DATA_HOME
data="$HOME/.local/share/cashpilot-desktop"
unit="$HOME/.config/systemd/user/cashpilot-helper.service"
other="$scratch/other/cashpilot-desktop"
mkdir -p "$data" "${unit%/*}" "${other%/*}"
cp "$binary" "$other"
printf '{"firstRunComplete":true,"mode":"lead","timezone":"Europe/Madrid"}\n' > "$data/config.json"
printf '[Service]\nExecStart="%s" --daemon --data-dir "%s"\n' "$other" "$data" > "$unit"
cp "$unit" "$scratch/unit"
# Each program of this version notes its place in the folder, also for a look.
timeout 30s "$other" --check > "$scratch/check" || true
grep -qF 'copy the data folder into backups/' "$scratch/check" || { cat "$scratch/check" >&2; exit 1; }
launch_window
expect_text 'start another copy of CashPilot Club'
expect_text 'not available yet'
if ! compgen -G "$data/backups/handover-*/config.json" > /dev/null || [[ ! -s "$data/data/.client_id" ]]; then
    echo "The start did not copy and update the earlier settings" >&2
    exit 1
fi
cmp "$unit" "$scratch/unit"
