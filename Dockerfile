# syntax=docker/dockerfile:1

### STAGE 0: Build static Web UI bundle natively on the builder CPU (arch-independent) ###
FROM --platform=$BUILDPLATFORM node:24-alpine AS web-builder
ARG WEB_UI_REPO=https://github.com/donkevlar/audiobookshelf-plus.git
ARG WEB_UI_REF=master
RUN apk add --no-cache git
WORKDIR /web
RUN git clone --depth 1 --branch "${WEB_UI_REF}" "${WEB_UI_REPO}" /web/repo
WORKDIR /web/repo/client
RUN --mount=type=cache,id=npm-cache,target=/root/.npm \
    npm ci && ROUTER_BASE_PATH="" npm run generate

### STAGE 1: Compile RustyShelf server binary with persistent BuildKit Cargo caches ###
FROM rust:alpine AS builder
ARG TARGETARCH
RUN apk add --no-cache musl-dev gcc pkgconfig
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN --mount=type=cache,id=cargo-registry-${TARGETARCH},target=/usr/local/cargo/registry \
    --mount=type=cache,id=cargo-git-${TARGETARCH},target=/usr/local/cargo/git \
    --mount=type=cache,id=cargo-target-${TARGETARCH},target=/src/target \
    cargo build --release --bin rustyshelf && \
    cp /src/target/release/rustyshelf /usr/local/bin/rustyshelf

### STAGE 2: Minimal runtime image ###
FROM alpine:3.21
RUN apk add --no-cache tzdata ffmpeg tini ca-certificates
WORKDIR /app
COPY --from=builder /usr/local/bin/rustyshelf /usr/local/bin/rustyshelf
COPY --from=web-builder /web/repo/client/dist /app/web/dist

ENV HOST=0.0.0.0 \
    PORT=80 \
    CONFIG_PATH=/config \
    METADATA_PATH=/metadata \
    WEB_DIST_PATH=/app/web/dist

EXPOSE 80
VOLUME ["/config", "/metadata"]

ENTRYPOINT ["/sbin/tini", "--"]
CMD ["rustyshelf", "serve"]
