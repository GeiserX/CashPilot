ARG BIN_LAYOUT=flat

FROM scratch AS bin-flat
COPY cashpilot-server /cashpilot-server

FROM scratch AS bin-multiarch
ARG TARGETARCH
COPY bin/${TARGETARCH}/cashpilot-server /cashpilot-server

FROM bin-${BIN_LAYOUT} AS bin-selected

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
ARG CASHPILOT_VERSION=dev
# .github/trivy/read-version.sh reads the version from the image env.
ENV CASHPILOT_VERSION=${CASHPILOT_VERSION}
LABEL org.opencontainers.image.version="${CASHPILOT_VERSION}"
WORKDIR /app
RUN useradd -M -u 1000 -g 0 -d /data -s /usr/sbin/nologin cashpilot \
    && install -d -m 0700 -o 1000 -g 0 /data /fleet
COPY probe.sh /app/probe.sh
COPY entrypoint.sh /app/entrypoint.sh
COPY cashpilot-cli.sh /usr/local/bin/cashpilot
COPY compat-python.sh /usr/local/bin/python
COPY --from=bin-selected /cashpilot-server /app/cashpilot-server
COPY scripts/cashpilot-gvisor /app/scripts/cashpilot-gvisor
COPY scripts/cashpilot-vm /app/scripts/cashpilot-vm
COPY services /app/services
COPY app/i18n /app/app/i18n
COPY app/themes.json /app/app/themes.json
COPY app/static /app/app/static
COPY web/dist-csr /app/web/dist-csr
COPY web/dist-hydrate /app/web/dist-hydrate
RUN chmod 0755 /app/entrypoint.sh /usr/local/bin/cashpilot /usr/local/bin/python /app/cashpilot-server
VOLUME ["/data"]
EXPOSE 8080 8443
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD ["timeout", "3s", "/bin/bash", "/app/probe.sh", "8080"]
ENTRYPOINT ["/app/entrypoint.sh", "/app/cashpilot-server", "serve", "--port", "8080"]
