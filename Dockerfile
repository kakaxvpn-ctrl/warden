# syntax=docker/dockerfile:1
# Multi-stage build with cargo-chef: dependencies are cached in their own layer.

FROM rust:1.91-slim-bookworm AS chef
RUN cargo install cargo-chef --locked
WORKDIR /app

FROM chef AS planner
COPY . .
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS builder
COPY --from=planner /app/recipe.json recipe.json
RUN cargo chef cook --release --recipe-path recipe.json
COPY . .
RUN cargo build --release --locked --bin warden

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates tzdata \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --no-create-home warden
COPY --from=builder /app/target/release/warden /usr/local/bin/warden
USER warden
ENV RUST_LOG=warden=info,warn
EXPOSE 8080
CMD ["/usr/local/bin/warden"]
