# syntax=docker/dockerfile:1

### STAGE 0: Build static Web UI bundle natively on the builder CPU (arch-independent) ###
FROM --platform=$BUILDPLATFORM node:24-alpine AS web-builder
ARG WEB_UI_REPO=https://github.com/donkevlar/audiobookshelf-plus.git
ARG WEB_UI_REF=master
RUN apk add --no-cache git rsvg-convert
WORKDIR /web
RUN git clone --depth 1 --branch "${WEB_UI_REF}" "${WEB_UI_REPO}" /web/repo
WORKDIR /web/repo/client
# Replace all static icons with RustyShelf Rust-gear icon and rebrand default Web UI strings
COPY images/icon.svg /web/repo/client/static/icon.svg
RUN rsvg-convert -w 48 -h 48 static/icon.svg -o static/icon48.png && \
    rsvg-convert -w 64 -h 64 static/icon.svg -o static/icon64.png && \
    rsvg-convert -w 192 -h 192 static/icon.svg -o static/icon192.png && \
    rsvg-convert -w 180 -h 180 static/icon.svg -o static/ios_icon.png && \
    rsvg-convert -w 512 -h 512 static/icon.svg -o static/Logo.png && \
    rsvg-convert -w 32 -h 32 static/icon.svg -o static/favicon.ico && \
    sed -i "s/Audiobookshelf Plus/RustyShelf/g" nuxt.config.js plugins/branding.js && \
    sed -i "s|type: 'image/x-icon', href: routerBasePath + '/favicon.ico'|type: 'image/svg+xml', href: routerBasePath + '/icon.svg'|g" nuxt.config.js && \
    sed -i "s/Audiobookshelf Logo/RustyShelf Logo/g" pages/login.vue && \
    sed -i 's/{{ $strings.HeaderLogin }}/RustyShelf/g' pages/login.vue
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
