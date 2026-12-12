#!/bin/bash
# Invoked under timeout. The smoke harness also checks the small JSON body.
set -eu
case ${1-} in 8080|8081) ;; *) exit 2 ;; esac
case ${2-200} in 200|503) ;; *) exit 2 ;; esac
exec 3<>"/dev/tcp/127.0.0.1/$1"
printf 'GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:%s\r\nConnection: close\r\n\r\n' "$1" >&3
read -r protocol status _ <&3
[[ $protocol == HTTP/1.1 && $status == "${2-200}" ]]
while IFS= read -r header <&3; do
    if [[ $header == $'\r' ]]; then
        cat <&3
        exit 0
    fi
done
exit 1
