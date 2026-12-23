FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c

RUN test "$(dpkg --print-architecture)" = amd64 \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 10001 -g 10001 -m 0750 /var/lib/srbminer

COPY VERSION ARCHIVE_SHA256 BINARY_SHA256 /usr/local/share/srbminer/
COPY --chmod=0555 entrypoint.sh /usr/local/bin/srbminer-entrypoint

ENV NVIDIA_DRIVER_CAPABILITIES=compute,utility
VOLUME ["/var/lib/srbminer"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/srbminer-entrypoint"]
CMD ["--version"]
