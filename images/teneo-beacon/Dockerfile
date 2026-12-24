FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

# Teneo publishes the Beacon CLI with no licence, so this image never holds the
# binary. The entrypoint downloads the pinned release at first start.
RUN case "$(dpkg --print-architecture)" in amd64|arm64) ;; *) exit 1 ;; esac \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0750 /var/lib/teneo-beacon

COPY VERSION BINARY_SHA256 /usr/local/share/teneo-beacon/
COPY --chmod=0555 entrypoint.sh /usr/local/bin/teneo-beacon-entrypoint

# The Beacon keeps its pairing and device id in $HOME/.teneo-beacon.
ENV HOME=/var/lib/teneo-beacon NO_COLOR=1
VOLUME ["/var/lib/teneo-beacon"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/teneo-beacon-entrypoint"]
CMD ["--quiet"]
