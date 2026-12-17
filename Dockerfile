# The image of jactionlint: the binary, shellcheck and pyflakes on Alpine, run as the user guest.
#
# BINARY says where the jactionlint binary comes from:
# - source (the default) builds it from the crates of the build context, the repository;
# - prebuilt takes the static Linux binary of the platform from the build context, at linux_amd64/jactionlint or
#   linux_arm64/jactionlint. The release (.github/workflows/release-v3.yaml) puts the binaries of its archives there.
ARG RUST_VER=1
ARG ALPINE_VER=latest
ARG BINARY=source

FROM rust:${RUST_VER}-alpine AS binary-source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates/
ARG JACTIONLINT_INSTALLED_FROM="installed by building from source"
ENV JACTIONLINT_INSTALLED_FROM=${JACTIONLINT_INSTALLED_FROM}
ENV CARGO_PROFILE_RELEASE_STRIP=symbols
RUN cargo build --release --locked --package jactionlint && cp target/release/jactionlint /jactionlint

FROM scratch AS binary-prebuilt
ARG TARGETOS
ARG TARGETARCH
COPY ${TARGETOS}_${TARGETARCH}/jactionlint /jactionlint

# hadolint ignore=DL3006
FROM binary-${BINARY} AS binary

FROM koalaman/shellcheck-alpine:stable AS shellcheck

FROM alpine:${ALPINE_VER}
COPY --from=binary --chmod=755 /jactionlint /usr/local/bin/
COPY --from=shellcheck /bin/shellcheck /usr/local/bin/shellcheck
RUN apk add --no-cache py3-pyflakes
USER guest
ENTRYPOINT ["/usr/local/bin/jactionlint"]
