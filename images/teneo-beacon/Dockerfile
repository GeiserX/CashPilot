FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

# Teneo publishes the Beacon CLI with no licence, so this image never holds the
# binary. The entrypoint downloads the pinned release at first start.
#
# The Beacon and its startup script need neither apt nor the util-linux tools
# (mount, login and their libraries). They carry most of the base image's known
# CVEs, so remove them. dpkg still checks dependencies: the build fails if a
# package that stays needs one of these.
RUN case "$(dpkg --print-architecture)" in amd64|arm64) ;; *) exit 1 ;; esac \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && dpkg --purge --force-remove-essential --force-remove-protected \
        apt libapt-pkg7.0 sqv util-linux bsdutils mount login \
        liblastlog2-2 libsmartcols1 libmount1 libblkid1 libuuid1 libsqlite3-0 \
    && install -d -o 10001 -g 10001 -m 0750 /var/lib/teneo-beacon

COPY VERSION BINARY_SHA256 /usr/local/share/teneo-beacon/
COPY --chmod=0555 entrypoint.sh /usr/local/bin/teneo-beacon-entrypoint

# The Beacon keeps its pairing and device id in $HOME/.teneo-beacon.
ENV HOME=/var/lib/teneo-beacon NO_COLOR=1
VOLUME ["/var/lib/teneo-beacon"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/teneo-beacon-entrypoint"]
CMD ["--quiet"]
