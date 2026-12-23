#!/usr/bin/env bash
# Open the application from its packed file and require it to live for 20 seconds with a
# window of its own on the screen.
#
#   packaging/desktop/open.sh CashPilot-Desktop-darwin-ARCH.zip
#   dbus-run-session -- xvfb-run -a packaging/desktop/open.sh CashPilot-Desktop-linux-amd64.tar.gz
#
# The application writes into the user's folders, so it is for a disposable CI runner.
set -euo pipefail
[ "${CI:-}" = true ] || { echo "run it on a disposable CI runner only" >&2; exit 2; }
archive=${1:?pass the packed application}
scratch=$(mktemp -d "${RUNNER_TEMP:?}/cashpilot-open.XXXXXX")
app=
cleanup() {
	if [ -n "$app" ]; then
		# The whole process group: the application starts helpers of its own.
		kill -TERM -- "-$app" 2> /dev/null || true
		for ((second = 0; second < 10; second++)); do
			kill -0 -- "-$app" 2> /dev/null || break
			sleep 1
		done
		kill -KILL -- "-$app" 2> /dev/null || true
		wait "$app" 2> /dev/null || true
	fi
	rm -rf -- "$scratch"
}
trap cleanup EXIT

# Print one line per window of process $1 that is at least 300 by 300 points.
windows_of() {
	if [ "$(uname)" = Darwin ]; then
		osascript -l JavaScript - "$1" <<-'JS'
			ObjC.import('CoreGraphics')
			function run([pid]) {
				// 17: on the screen, without the desktop's own elements.
				const all = ObjC.deepUnwrap(ObjC.castRefToObject($.CGWindowListCopyWindowInfo(17, 0)))
				return all
					.filter(w => w.kCGWindowOwnerPID === Number(pid) && w.kCGWindowLayer === 0)
					.map(w => w.kCGWindowBounds)
					.filter(b => b.Width >= 300 && b.Height >= 300)
					.map(b => `window ${b.Width}x${b.Height}`)
					.join('\n')
			}
		JS
	else
		local id size
		for id in $(xdotool search --onlyvisible --all --pid "$1" --name CashPilot || true); do
			size=$(xdotool getwindowgeometry "$id" | sed -n 's/^ *Geometry: //p')
			if [ "${size%x*}" -ge 300 ] && [ "${size#*x}" -ge 300 ]; then echo "window $size"; fi
		done
	fi
}

if [ "$(uname)" = Darwin ]; then
	ditto -x -k "$archive" "$scratch"
	binary="$scratch/cashpilot-desktop.app/Contents/MacOS/CashPilot Desktop"
else
	tar -xzf "$archive" -C "$scratch"
	binary="$scratch/CashPilot Desktop"
	export GDK_BACKEND=x11 LIBGL_ALWAYS_SOFTWARE=1 WEBKIT_DISABLE_DMABUF_RENDERER=1
fi
set -m # Gives the application a process group of its own.
"$binary" &
app=$!
set +m
for ((second = 1; second <= 20; second++)); do
	sleep 1
	if ! kill -0 "$app" 2> /dev/null; then
		code=0
		wait "$app" || code=$?
		echo "::error::the application ended after $second s with exit code $code" >&2
		exit 1
	fi
done
windows=$(windows_of "$app")
[ -n "$windows" ] || { echo "::error::the application runs but shows no window" >&2; exit 1; }
echo "$(basename "$archive"): open for 20 s, $windows"
