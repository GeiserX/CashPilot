# ClusterFuzzLite build image. Both bases are pinned by digest: the OSS-Fuzz
# Python builder (clang, libFuzzer, compile_python_fuzzer) and the uv image
# Dockerfile builds with.
FROM ghcr.io/astral-sh/uv:0.13.13@sha256:b22461f453ec935bce4a4c3f81f6a0b108868936a28d19ba268187a561bb27af AS uv

FROM gcr.io/oss-fuzz-base/base-builder-python@sha256:135280f34fd139600eba70c005ac077991e70fee6e10f2dd546949c8ec1ef4aa
COPY --from=uv /uv /usr/local/bin/uv
COPY . $SRC/cashpilot
WORKDIR $SRC/cashpilot
COPY .clusterfuzzlite/build.sh $SRC/
