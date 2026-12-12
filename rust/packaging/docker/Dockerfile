FROM debian:bookworm-slim
WORKDIR /app
RUN install -d -m 0700 -o 1000 -g 0 /data
COPY probe.sh /app/probe.sh
COPY cashpilot-server /app/cashpilot-server
USER 1000:0
VOLUME ["/data"]
EXPOSE 8080 8443
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD ["timeout", "3s", "/bin/bash", "/app/probe.sh", "8080"]
ENTRYPOINT ["/app/cashpilot-server", "--disposable", "--port", "8080"]
