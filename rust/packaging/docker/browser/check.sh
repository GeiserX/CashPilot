#!/bin/sh
# The image's health check. Docker keeps its output, so the worker reads the state of the
# sandbox from an inspect and needs no command of its own inside the container.
# `browser-runtime` parses this line: change both together.
set -u
browser=0 renderers=0 unsandboxed=0 debugging=0
for p in /proc/[0-9]*; do
    args=$(tr '\0' ' ' 2>/dev/null < "$p/cmdline") || continue
    # An address can hold any of the words below. It comes after `--`, where Chrome reads no options.
    args="${args%% -- *} "
    # The first process keeps the name it was started with, and its children use Chrome's own.
    case "$args" in /usr/bin/google-chrome-stable\ * | /opt/google/chrome/chrome\ *) ;; *) continue ;; esac
    case "$args" in
        *" --no-sandbox "*|*" --disable-seccomp-filter-sandbox "*|*" --disable-namespace-sandbox "*) unsandboxed=$((unsandboxed + 1)) ;;
    esac
    case "$args" in *" --remote-debugging"*) debugging=$((debugging + 1)) ;; esac
    case "$args" in
        *" --type=renderer "*)
            # A process that ended meanwhile has no status and does not count.
            status=$(cat "$p/status" 2>/dev/null) || continue
            renderers=$((renderers + 1))
            # Its own PID namespace, and Chrome's filter on top of the container's.
            echo "$status" | awk '
                $1 == "NSpid:" { ns = NF - 1 }
                $1 == "Seccomp:" { mode = $2 }
                $1 == "Seccomp_filters:" { filters = $2 }
                END { exit !(ns >= 2 && mode == 2 && filters >= 2) }' ||
                unsandboxed=$((unsandboxed + 1))
            ;;
        *" --type="*) ;;
        *) browser=$((browser + 1)) ;;
    esac
done
display=0
[ -S /run/cashpilot/vnc/display.sock ] && display=1
# Only what this user opened: Docker's own DNS listens here too, and inside a tunnel so does the
# sidecar. Both belong to root, and nothing in this container can become root.
listeners=$(cat /proc/net/tcp /proc/net/tcp6 2>/dev/null | awk -v me="$(id -u)" '$4 == "0A" && $8 == me' | wc -l)
echo "cashpilot-browser display=$display browser=$browser renderers=$renderers unsandboxed=$unsandboxed debugging=$debugging listeners=$((listeners))"
[ "$display" = 1 ] && [ "$browser" -ge 1 ] && [ "$unsandboxed" = 0 ] && [ "$debugging" = 0 ] && [ "$((listeners))" = 0 ]
