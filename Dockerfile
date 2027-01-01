# Everything build.sh needs: Rust for the receivers, a cross compiler for the sender, tools for the tests.
FROM rust:1-slim-trixie
RUN dpkg --add-architecture arm64 && apt-get update && apt-get install -y --no-install-recommends \
    gcc gcc-aarch64-linux-gnu libc6-dev libc6-dev-arm64-cross pkg-config wayland-protocols libwayland-bin \
    libwayland-dev liblz4-dev libwayland-dev:arm64 liblz4-dev:arm64 \
    shellcheck python3 jq sudo procps curl ca-certificates \
  && rm -rf /var/lib/apt/lists/*
RUN rustup target add aarch64-unknown-linux-musl
