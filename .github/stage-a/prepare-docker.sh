#!/usr/bin/env bash
# Make a fresh Linux VM ready for Stage A: Docker with a label that marks it as throwaway, a registry
# on 127.0.0.1 for the unpublished test images, and the compose files of the old release.
#   sudo prepare-docker.sh     on a new Debian 13 VM, or on a GitHub-hosted runner
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
old=${OLD_VERSION:-3.7.3}

install_docker() {
    apt-get -qq update
    apt-get -qq install -y ca-certificates curl >/dev/null
    curl -fsSL https://download.docker.com/linux/debian/gpg -o /etc/apt/keyrings/docker.asc
    # shellcheck source=/dev/null
    echo "deb [arch=$(dpkg --print-architecture) signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/debian $(. /etc/os-release && echo "$VERSION_CODENAME") stable" > /etc/apt/sources.list.d/docker.list
    apt-get -qq update
    apt-get -qq install -y docker-ce docker-ce-cli containerd.io docker-buildx-plugin docker-compose-plugin \
        python3 nftables iptables iproute2 util-linux gcc libc6-dev sqlite3 >/dev/null
}

# The compose files that a user of the old release really got: the release assets, not the git tag.
fetch_old() {
    dir=$here/assets/v$old
    mkdir -p "$dir"
    for f in SHA256SUMS docker-compose.yml docker-compose.fleet.yml docker-compose.worker.yml; do
        curl -fsSL --retry 3 -o "$dir/$f" "https://github.com/GeiserX/CashPilot/releases/download/v$old/$f"
    done
    (cd "$dir" && grep -E ' \*?docker-compose[a-z.]*\.yml$' SHA256SUMS | sha256sum -c -)
}

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
# A GitHub-hosted runner is a new VM for each job and comes with Docker.
if command -v docker >/dev/null && [ "${RUNNER_ENVIRONMENT:-}" != github-hosted ] && ! grep -q cashpilot.stage-a=throwaway <<< "$(docker info --format '{{.Labels}}')"; then
    echo "refused: this machine already has a Docker that is not a Stage A one" >&2
    exit 1
fi
export DEBIAN_FRONTEND=noninteractive
mkdir -p /etc/docker /etc/apt/keyrings
# The label is what lets the test scripts trust this Docker. The mirror is asked first for every
# Docker Hub image: it has only the unpublished test images, everything else comes from Docker Hub.
cat > /etc/docker/daemon.json <<'JSON'
{"labels": ["cashpilot.stage-a=throwaway"], "registry-mirrors": ["http://127.0.0.1:5000"]}
JSON
if [ "${RUNNER_ENVIRONMENT:-}" = github-hosted ]; then systemctl restart docker; else install_docker; fi
docker inspect stage-a-registry >/dev/null 2>&1 ||
    docker run -d --name stage-a-registry --restart always -p 127.0.0.1:5000:5000 registry:3 >/dev/null
fetch_old
docker version --format 'Docker {{.Server.Version}} {{.Server.Arch}}'
docker compose version
