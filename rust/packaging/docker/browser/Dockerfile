# Google Chrome on a display that only a private Unix socket reaches. Build context: the
# folder above this one, with bin/<arch>/cashpilot-vnc-stdio in it (README.md).
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979

RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        ca-certificates curl fonts-liberation fonts-noto-color-emoji openbox tigervnc-standalone-server tini x11-xserver-utils \
    && rm -rf /var/lib/apt/lists/*

# From chrome-version.sh. No default: a Chrome that nobody chose must not ship.
ARG CHROME_VERSION
ARG CHROME_SHA256_AMD64
ARG CHROME_SHA256_ARM64
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) sha=$CHROME_SHA256_AMD64 ;; \
        arm64) sha=$CHROME_SHA256_ARM64 ;; \
        *) echo "Chrome has no package for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl -fsSL --retry 3 -o /tmp/chrome.deb \
        "https://dl.google.com/linux/chrome/deb/pool/main/g/google-chrome-stable/google-chrome-stable_${CHROME_VERSION}_${TARGETARCH}.deb"; \
    echo "$sha  /tmp/chrome.deb" | sha256sum -c -; \
    apt-get update; \
    DEBIAN_FRONTEND=noninteractive DPKG_DEB_THREADS_MAX=1 apt-get install -y --no-install-recommends /tmp/chrome.deb; \
    rm -rf /tmp/chrome.deb /etc/apt/sources.list.d/google-chrome* /etc/cron.daily/google-chrome /var/lib/apt/lists/*; \
    groupadd -g 1000 browser; \
    useradd -u 1000 -g 1000 -d /data/home -s /usr/sbin/nologin browser; \
    install -d -m 0700 -o 1000 -g 1000 /data /data/profile /data/home /run/cashpilot /run/cashpilot/vnc; \
    install -d -m 0755 /etc/cashpilot /etc/opt/chrome/policies/managed /run/cashpilot-secret; \
    ln -s /run/cashpilot-secret/extensions-policy.json /etc/opt/chrome/policies/managed/10-cashpilot-extensions.json

COPY browser/openbox-rc.xml /etc/cashpilot/openbox-rc.xml
COPY browser/policy.json /etc/opt/chrome/policies/managed/00-cashpilot-static.json
COPY browser/entrypoint.sh /usr/local/bin/cashpilot-browser
COPY browser/check.sh /usr/local/bin/cashpilot-browser-check
COPY bin/${TARGETARCH}/cashpilot-vnc-stdio /usr/local/bin/cashpilot-vnc-stdio
RUN chmod 0644 /etc/cashpilot/openbox-rc.xml /etc/opt/chrome/policies/managed/00-cashpilot-static.json \
    && chmod 0755 /usr/local/bin/cashpilot-browser /usr/local/bin/cashpilot-browser-check /usr/local/bin/cashpilot-vnc-stdio

ARG CASHPILOT_VERSION=dev
# .github/trivy/read-version.sh reads the version from the image env.
ENV CASHPILOT_VERSION=${CASHPILOT_VERSION} HOME=/data/home XDG_CONFIG_HOME=/data/home/.config XDG_CACHE_HOME=/tmp/browser-cache
LABEL org.opencontainers.image.version="${CASHPILOT_VERSION}" io.cashpilot.chrome-version="${CHROME_VERSION}"
USER 1000:1000
WORKDIR /data/home
HEALTHCHECK --interval=60s --timeout=20s --start-period=90s --retries=3 CMD ["/usr/local/bin/cashpilot-browser-check"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/cashpilot-browser"]
