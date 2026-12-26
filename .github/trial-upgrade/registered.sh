#!/bin/bash
# Called by upgrade() after it has checked the disposable engine and seeded its containers.
set -euo pipefail
unset DOCKER_HOST DOCKER_CONTEXT
[[ "$GITHUB_ACTIONS" == true && "$RUNNER_ENVIRONMENT" == github-hosted && "$(uname)" == Linux ]]
[[ "$HOME" == "$RUNNER_TEMP"/cpapp.* && "$TRIAL_GO" == "$RUNNER_TEMP"/CashPilot-Desktop ]]
[[ $# == 4 && "$1" =~ ^(9|10|11)$ ]]
user=cptrial$1
home=/home/$user
[[ ! -e "$home" ]]
if id "$user" >/dev/null 2>&1; then exit 1; fi
sudo -n useradd --create-home --home-dir "$home" "$user"
uid=$(id -u "$user")
runtime=/run/user/$uid
as_user() {
    sudo -n -u "$user" -- env -i HOME="$home" USER="$user" PATH=/usr/bin:/bin \
        XDG_RUNTIME_DIR="$runtime" DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/bus" \
        GITHUB_ACTIONS=true RUNNER_ENVIRONMENT=github-hosted "$@"
}
cleanup() {
    as_user systemctl --user disable --now cashpilot-helper.service >/dev/null 2>&1 || true
    sudo -n loginctl disable-linger "$user"
}
trap cleanup EXIT
sudo -n install -m 755 "$TRIAL_GO" "$home/CashPilot-Desktop"
sudo -n install -m 755 "$RUNNER_TEMP/cashpilot-desktop" "$home/cashpilot-desktop"
sudo -n install -m 755 "$(cat "$RUNNER_TEMP/program")" "$home/probe"
sudo -n touch "$home/.hosted-trial"
sudo -n loginctl enable-linger "$user"
sudo -n systemctl start "user@$uid.service"
cd /
as_user systemctl --user show-environment >/dev/null
as_user "$home/CashPilot-Desktop" seed "$2" "$3" "$4"
as_user timeout 120 "$home/probe" --exact registered --ignored --nocapture
