# Multi-stage build. No database is needed at build time (sqlx uses the
# runtime-checked query API, not the compile-time macros).

FROM rust:1-bookworm AS builder
# protobuf-compiler: yellowstone-grpc-proto codegen. TLS is rustls, so no openssl.
RUN apt-get update && apt-get install -y --no-install-recommends protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY Cargo.toml ./
COPY src ./src
COPY migrations ./migrations
RUN cargo build --release --locked || cargo build --release

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=builder /app/target/release/pumpfun-bot /usr/local/bin/pumpfun-bot
COPY config.toml ./config.toml
COPY migrations ./migrations
COPY web ./web
EXPOSE 3030
# Default to the read-only dashboard; override the command for detect/watch/etc.
CMD ["pumpfun-bot", "serve", "--addr", "0.0.0.0:3030"]
