# syntax=docker/dockerfile:1

FROM rust:1.99-bookworm AS builder
WORKDIR /app
COPY Cargo.toml ./
COPY crates ./crates
COPY migrations ./migrations
COPY replay ./replay
COPY web/sites/urchin/public/replay-assets/nick-skins.json ./web/sites/urchin/public/replay-assets/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/replay/target \
    cargo build --release --manifest-path replay/Cargo.toml -p replay-recorder \
 && cp replay/target/release/replay-recorder /usr/local/bin/

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates iproute2 wireguard-tools \
 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /usr/local/bin/replay-recorder /usr/local/bin/
CMD ["sh", "-c", "wg-quick up wg0 && exec replay-recorder serve"]
