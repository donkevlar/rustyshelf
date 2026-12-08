# syntax=docker/dockerfile:1
FROM rust:alpine AS builder
RUN apk add --no-cache musl-dev gcc pkgconfig
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo build --release --bin rustyshelf

FROM alpine:3.21
RUN apk add --no-cache tzdata ffmpeg tini ca-certificates
WORKDIR /app
COPY --from=builder /src/target/release/rustyshelf /usr/local/bin/rustyshelf

ENV HOST=0.0.0.0 \
    PORT=80 \
    CONFIG_PATH=/config \
    METADATA_PATH=/metadata

EXPOSE 80
VOLUME ["/config", "/metadata"]

ENTRYPOINT ["/sbin/tini", "--"]
CMD ["rustyshelf", "serve"]
