FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

# The miner and its startup script need neither apt nor the util-linux tools
# (mount, login and their libraries). They carry most of the base image's known
# CVEs, so remove them. dpkg still checks dependencies: the build fails if a
# package that stays needs one of these.
RUN test "$(dpkg --print-architecture)" = amd64 \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && dpkg --purge --force-remove-essential --force-remove-protected \
        apt libapt-pkg7.0 sqv util-linux bsdutils mount login \
        liblastlog2-2 libsmartcols1 libmount1 libblkid1 libuuid1 libsqlite3-0 \
    && install -d -o 10001 -g 10001 -m 0750 /var/lib/srbminer

RUN rm /usr/lib/x86_64-linux-gnu/librt.so.1* && ldconfig

COPY VERSION ARCHIVE_SHA256 BINARY_SHA256 /usr/local/share/srbminer/
COPY --chmod=0555 entrypoint.sh /usr/local/bin/srbminer-entrypoint

ENV NVIDIA_DRIVER_CAPABILITIES=compute,utility
VOLUME ["/var/lib/srbminer"]
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/srbminer-entrypoint"]
CMD ["--version"]
