# syntax=docker/dockerfile:1

FROM rust:1.94-bookworm AS builder
WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY README.md ./
COPY src ./src
COPY migrations ./migrations

ARG BUILD_JOBS=2
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --locked --jobs "$BUILD_JOBS" \
    && cp target/release/botai /usr/local/bin/botai

FROM builder AS updater
RUN rustup component add rustfmt clippy \
    && apt-get update \
    && apt-get install -y --no-install-recommends python3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 botai \
    && useradd --uid 10001 --gid botai --no-create-home --shell /usr/sbin/nologin botai \
    && install -d -o botai -g botai /state /updates /build/target
RUN --mount=type=cache,id=/build/target,target=/target-cache \
    --mount=type=cache,id=/usr/local/cargo/registry,target=/registry-cache \
    cp -a /target-cache/. /build/target/ \
    && mkdir -p /usr/local/cargo/registry \
    && cp -a /registry-cache/. /usr/local/cargo/registry/ \
    && chown -R 10001:10001 /build/target /usr/local/cargo
COPY deployment/updater.py /usr/local/bin/botai-updater.py
COPY deployment/policy_checks.rs /opt/policy_checks.rs
USER 10001:10001
WORKDIR /state
ENV HOME=/state CARGO_TARGET_DIR=/build/target
ENTRYPOINT ["python3", "-u", "/usr/local/bin/botai-updater.py", "worker"]

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libsqlite3-0 python3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 botai \
    && useradd --uid 10001 --gid botai --no-create-home --shell /usr/sbin/nologin botai \
    && install -d -o botai -g botai /app/data

COPY --from=builder /usr/local/bin/botai /usr/local/bin/botai
COPY --from=builder /build /opt/source
COPY deployment/updater.py /usr/local/bin/botai-updater.py
WORKDIR /app
USER 10001:10001
ENV DATABASE_URL=sqlite:///app/data/botai.db RUST_LOG=botai=info
STOPSIGNAL SIGINT
ENTRYPOINT ["python3", "-u", "/usr/local/bin/botai-updater.py", "supervise"]
