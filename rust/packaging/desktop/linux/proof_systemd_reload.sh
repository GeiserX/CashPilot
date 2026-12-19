#!/usr/bin/env bash
# C1b OS proof (Linux): prove in a throwaway, uniquely named systemd container
# that rewriting a systemd --user unit on disk and running
# `systemctl --user daemon-reload` keeps the running unit's PID alive and makes
# the next start use the new ExecStart.
set -euo pipefail

RAND="$(LC_ALL=C tr -dc 'a-z0-9' </dev/urandom | head -c 8 || echo $$)"
NAME="cp-c1b-systemd-proof-${RAND}"
IMG="cp-c1b-systemd-img:${RAND}"

CREATED_IMG=0
CREATED_CTR=0

run_docker() {
    if command -v taskpolicy >/dev/null 2>&1; then
        taskpolicy -b docker "$@"
    else
        docker "$@"
    fi
}

# Remove what this run created, try both removals, and fail an otherwise passing proof
# when one of them fails. An earlier failure keeps its own exit status.
cleanup() {
    local rc=$? failed=0
    if [ "$CREATED_CTR" = 1 ] && ! run_docker rm -f "$NAME" >/dev/null 2>&1; then
        echo "cleanup: could not remove container $NAME" >&2
        failed=1
    fi
    if [ "$CREATED_IMG" = 1 ] && ! run_docker rmi -f "$IMG" >/dev/null 2>&1; then
        echo "cleanup: could not remove image $IMG" >&2
        failed=1
    fi
    if [ "$rc" = 0 ] && [ "$failed" = 1 ]; then
        exit 1
    fi
}
trap cleanup EXIT

# Build a minimal throwaway systemd image from cached ubuntu:24.04
docker build -q -t "$IMG" - <<'DOCKERFILE' >/dev/null
FROM ubuntu:24.04
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq \
    && apt-get install -y -qq --no-install-recommends systemd systemd-sysv dbus dbus-user-session \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -s /bin/bash tester
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
DOCKERFILE
CREATED_IMG=1

# Create, record ownership, then start: a start that fails after creation still leaves
# a container this run owns, and cleanup removes it.
docker create --name "$NAME" --privileged --cgroupns=host \
    --tmpfs /run --tmpfs /run/lock --tmpfs /tmp \
    "$IMG" >/dev/null
CREATED_CTR=1
docker start "$NAME" >/dev/null

# Wait for systemd PID 1 to finish booting
for _ in $(seq 1 40); do
    # `is-system-running` exits non-zero for `degraded`; read its output, not its status.
    state="$(docker exec "$NAME" systemctl is-system-running 2>/dev/null || true)"
    if [ "$state" = running ] || [ "$state" = degraded ]; then
        break
    fi
    sleep 0.5
done

# Start tester's user@UID systemd instance
TESTER_UID="$(docker exec "$NAME" id -u tester)"
docker exec "$NAME" loginctl enable-linger tester
docker exec "$NAME" systemctl start "user@${TESTER_UID}.service"
for _ in $(seq 1 30); do
    state="$(docker exec "$NAME" su - tester -c "XDG_RUNTIME_DIR=/run/user/${TESTER_UID} systemctl --user is-system-running" 2>/dev/null || true)"
    if [ "$state" = running ] || [ "$state" = degraded ]; then
        break
    fi
    sleep 0.5
done

run_user() {
    docker exec "$NAME" su - tester -c "XDG_RUNTIME_DIR=/run/user/${TESTER_UID} DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/${TESTER_UID}/bus $1"
}

run_user 'mkdir -p ~/.config/systemd/user /tmp/cp-proof'

# Step 1: Write v1 unit and start it
run_user 'cat > ~/.config/systemd/user/cashpilot-proof.service <<EOF
[Unit]
Description=CashPilot C1b Proof

[Service]
Type=simple
ExecStart=/bin/sh -c "echo \$\$ > /tmp/cp-proof/v1.ran; exec /bin/sleep 120"
Restart=always

[Install]
WantedBy=default.target
EOF'

run_user 'systemctl --user daemon-reload && systemctl --user start cashpilot-proof.service'
for _ in $(seq 1 20); do
    run_user 'test -s /tmp/cp-proof/v1.ran' && break
    sleep 0.2
done
run_user 'test -s /tmp/cp-proof/v1.ran' || { echo "FAIL: v1 did not write its marker" >&2; exit 1; }
PID_V1="$(run_user 'systemctl --user show -p MainPID --value cashpilot-proof.service')"
[[ "$PID_V1" -gt 0 ]] || { echo "FAIL: v1 MainPID invalid ($PID_V1)" >&2; exit 1; }
echo "step1: v1 started MainPID=${PID_V1} container=${NAME}"

# Step 2: Rewrite unit to v2 and run daemon-reload (NO stop/restart)
run_user 'cat > ~/.config/systemd/user/cashpilot-proof.service <<EOF
[Unit]
Description=CashPilot C1b Proof

[Service]
Type=simple
ExecStart=/bin/sh -c "echo \$\$ > /tmp/cp-proof/v2.ran; exec /bin/sleep 120"
Restart=always

[Install]
WantedBy=default.target
EOF'

run_user 'systemctl --user daemon-reload'
sleep 1

PID_AFTER_RELOAD="$(run_user 'systemctl --user show -p MainPID --value cashpilot-proof.service')"
[[ "$PID_AFTER_RELOAD" == "$PID_V1" ]] || { echo "FAIL: MainPID changed on daemon-reload (${PID_V1} -> ${PID_AFTER_RELOAD})" >&2; exit 1; }
run_user 'test ! -e /tmp/cp-proof/v2.ran' || { echo "FAIL: v2 ran unexpectedly on daemon-reload" >&2; exit 1; }
EXEC_AFTER_RELOAD="$(run_user 'systemctl --user show -p ExecStart --value cashpilot-proof.service')"
grep -q "v2.ran" <<<"$EXEC_AFTER_RELOAD" || { echo "FAIL: daemon-reload did not load v2 ExecStart: $EXEC_AFTER_RELOAD" >&2; exit 1; }
echo "step2: daemon-reload kept MainPID=${PID_AFTER_RELOAD} alive and loaded v2 ExecStart"

# Step 3: Next start (restart) uses the new v2 ExecStart
run_user 'systemctl --user restart cashpilot-proof.service'
for _ in $(seq 1 20); do
    run_user 'test -s /tmp/cp-proof/v2.ran' && break
    sleep 0.2
done
PID_V2="$(run_user 'systemctl --user show -p MainPID --value cashpilot-proof.service')"
[[ "$PID_V2" -gt 0 && "$PID_V2" != "$PID_V1" ]] || { echo "FAIL: v2 MainPID invalid (${PID_V2})" >&2; exit 1; }
run_user 'test -s /tmp/cp-proof/v2.ran' || { echo "FAIL: v2 marker not written" >&2; exit 1; }
echo "step3: next start launched v2 MainPID=${PID_V2} with new ExecStart"
echo "PASS: Linux systemd --user daemon-reload proof succeeded"
