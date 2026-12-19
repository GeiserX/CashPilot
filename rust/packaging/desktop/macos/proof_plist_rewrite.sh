#!/usr/bin/env bash
# C1b OS proof (macOS): prove that rewriting a LaunchAgent plist on disk does
# NOT kill or reload the running job, `launchctl print` still reports the old
# ProgramArguments until next load, and the new ProgramArguments take effect on
# the next bootout + bootstrap (simulating next login).
set -euo pipefail

UID_NUM="$(id -u)"
RAND="$(LC_ALL=C tr -dc 'a-z0-9' </dev/urandom | head -c 8 || echo $$)"
LABEL="cloud.cashpilot.test.${RAND}"
PLIST="$HOME/Library/LaunchAgents/${LABEL}.plist"
WORKDIR="$(mktemp -d "${TMPDIR:-/tmp}/cp-c1b-macos-${RAND}.XXXXXX")"
STATE_V1="${WORKDIR}/v1.ran"
STATE_V2="${WORKDIR}/v2.ran"

# Unload the job, and fail an otherwise passing proof when it is still loaded after a
# failed bootout. A job that is already gone is a clean exit.
cleanup() {
    local rc=$? failed=0
    if ! launchctl bootout "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1 \
        && launchctl print "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1; then
        echo "cleanup: LaunchAgent ${LABEL} is still loaded; remove it with: launchctl bootout gui/${UID_NUM}/${LABEL}" >&2
        failed=1
    fi
    if ! rm -f "$PLIST"; then
        echo "cleanup: could not remove $PLIST" >&2
        failed=1
    fi
    if ! rm -rf "$WORKDIR"; then
        echo "cleanup: could not remove $WORKDIR" >&2
        failed=1
    fi
    if [ "$rc" = 0 ] && [ "$failed" = 1 ]; then
        exit 1
    fi
}
trap cleanup EXIT

mkdir -p "$HOME/Library/LaunchAgents"

xml_escape() {
    local s="$1"
    # Escape the replacement '&': with Bash 5.2 patsub_replacement on, a bare '&'
    # in the replacement stands for the matched text.
    s="${s//&/\&amp;}"
    s="${s//$'\r'/\&#13;}"
    s="${s//</\&lt;}"
    s="${s//>/\&gt;}"
    s="${s//\"/\&quot;}"
    s="${s//\'/\&apos;}"
    printf '%s' "$s"
}

write_plist() {
    local marker_xml out_xml err_xml label_xml
    marker_xml="$(xml_escape "$1")"
    out_xml="$(xml_escape "${WORKDIR}/out.log")"
    err_xml="$(xml_escape "${WORKDIR}/err.log")"
    label_xml="$(xml_escape "${LABEL}")"
    cat >"$PLIST" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>${label_xml}</string>
    <key>ProgramArguments</key>
    <array>
        <string>/bin/sh</string>
        <string>-c</string>
        <string>echo "\$\$" &gt; "\$1"; exec /bin/sleep 120</string>
        <string>--</string>
        <string>${marker_xml}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>StandardOutPath</key>
    <string>${out_xml}</string>
    <key>StandardErrorPath</key>
    <string>${err_xml}</string>
</dict>
</plist>
EOF
}

write_plist "$STATE_V1"
launchctl bootstrap "gui/${UID_NUM}" "$PLIST"

# Wait for v1 to start
for _ in $(seq 1 30); do
    [[ -s "$STATE_V1" ]] && break
    sleep 0.2
done
[[ -s "$STATE_V1" ]] || { echo "FAIL: v1 job never started" >&2; exit 1; }
PID_V1="$(cat "$STATE_V1")"
kill -0 "$PID_V1" || { echo "FAIL: v1 pid $PID_V1 not alive" >&2; exit 1; }
echo "step1: v1 started pid=${PID_V1} label=${LABEL}"

# Step 2: rewrite plist on disk WITHOUT bootout/bootstrap
write_plist "$STATE_V2"
sleep 1

# Verify v1 keeps running with the same PID and v2 has NOT started
kill -0 "$PID_V1" || { echo "FAIL: v1 pid $PID_V1 died after plist rewrite" >&2; exit 1; }
[[ ! -e "$STATE_V2" ]] || { echo "FAIL: v2 started unexpectedly on plist rewrite" >&2; exit 1; }
echo "step2: v1 still alive pid=${PID_V1} after plist rewrite"

# Step 3: verify launchctl print still has the old v1 args
PRINT_BEFORE="$(launchctl print "gui/${UID_NUM}/${LABEL}")"
grep -q "v1.ran" <<<"$PRINT_BEFORE" || { echo "FAIL: launchctl print did not retain v1 args" >&2; exit 1; }
echo "step3: launchctl print still holds old v1 args"

# Step 4: simulate next login via bootout + bootstrap -> v2 takes effect
launchctl bootout "gui/${UID_NUM}/${LABEL}"
for _ in $(seq 1 20); do
    kill -0 "$PID_V1" 2>/dev/null || break
    sleep 0.2
done
launchctl bootstrap "gui/${UID_NUM}" "$PLIST"
for _ in $(seq 1 30); do
    [[ -s "$STATE_V2" ]] && break
    sleep 0.2
done
[[ -s "$STATE_V2" ]] || { echo "FAIL: v2 job never started after reload" >&2; exit 1; }
PID_V2="$(cat "$STATE_V2")"
[[ "$PID_V2" != "$PID_V1" ]] || { echo "FAIL: v2 pid equals v1 pid" >&2; exit 1; }
PRINT_AFTER="$(launchctl print "gui/${UID_NUM}/${LABEL}")"
grep -q "v2.ran" <<<"$PRINT_AFTER" || { echo "FAIL: launchctl print did not show v2 args" >&2; exit 1; }
echo "step4: next load started v2 pid=${PID_V2} with new args"

# Step 5: cleanup via trap (bootout + remove plist)
echo "PASS: macOS LaunchAgent rewrite proof succeeded"
