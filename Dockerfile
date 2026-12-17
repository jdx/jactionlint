# The image of arbitre: the binary, shellcheck and pyflakes on Alpine, run as the user guest.
#
# BINARY says where the arbitre binary comes from:
# - source (the default) builds it from the crates of the build context, the repository;
# - prebuilt takes the static Linux binary of the platform from the build context, at linux_amd64/arbitre or
#   linux_arm64/arbitre. The release (.github/workflows/release-v3.yaml) puts the binaries of its archives there.
ARG RUST_VER=1
ARG ALPINE_VER=latest
ARG BINARY=source

FROM rust:${RUST_VER}-alpine AS binary-source
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates/
ARG ARBITRE_INSTALLED_FROM="installed by building from source"
ENV ARBITRE_INSTALLED_FROM=${ARBITRE_INSTALLED_FROM}
ENV CARGO_PROFILE_RELEASE_STRIP=symbols
RUN cargo build --release --locked --package arbitre && cp target/release/arbitre /arbitre

FROM scratch AS binary-prebuilt
ARG TARGETOS
ARG TARGETARCH
COPY ${TARGETOS}_${TARGETARCH}/arbitre /arbitre

# hadolint ignore=DL3006
FROM binary-${BINARY} AS binary

FROM koalaman/shellcheck-alpine:stable AS shellcheck

FROM alpine:${ALPINE_VER}
COPY --from=binary --chmod=755 /arbitre /usr/local/bin/
COPY --from=shellcheck /bin/shellcheck /usr/local/bin/shellcheck
RUN apk add --no-cache py3-pyflakes
USER guest
ENTRYPOINT ["/usr/local/bin/arbitre"]
