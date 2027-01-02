#!/usr/bin/env bash
# Take the server and worker programs of the released 4.0.5 images into a folder:
#   released-programs.sh <new folder>
# These pins stay on 4.0.5, because the mixed-version tests are about that release.
set -euo pipefail

SERVER=drumsergio/cashpilot@sha256:02e5d97521f75b3f773b198cafc8962977b9a53be076289f2a16e98ea865b3f0
WORKER=drumsergio/cashpilot-worker@sha256:48baca430d99c466df5816e0a0cea9e084c3e70c2ae02ef14276ee2555b38fed

mkdir "$1"
for program in "$SERVER cashpilot-server" "$WORKER cashpilot-worker"; do
    read -r image name <<< "$program"
    container=$(docker create "$image")
    docker cp "$container:/app/$name" "$1/"
    docker rm "$container" > /dev/null
done
