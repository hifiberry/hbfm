# syntax=docker/dockerfile:1
FROM rust:1-bookworm AS builder
WORKDIR /build

# Build the dependencies first, against stub sources, so that this layer is
# cached until Cargo.toml or Cargo.lock change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo '' > src/lib.rs \
    && echo 'fn main() {}' > src/main.rs \
    && cargo build --release \
    && rm -rf src target/release/deps/hbfm* target/release/hbfm* target/release/.fingerprint/hbfm*

# migrations/ and templates/ are compiled into the binary.
COPY migrations ./migrations
COPY templates ./templates
COPY src ./src
RUN touch src/lib.rs src/main.rs && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --shell /usr/sbin/nologin hbfm
COPY --from=builder /build/target/release/hbfm /usr/local/bin/hbfm
USER hbfm
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
    CMD curl -fs http://localhost:8080/health || exit 1
ENTRYPOINT ["hbfm"]
CMD ["serve"]
