# um-indexer container.
#
# Built from the workspace root, not from this directory: cargo needs the whole workspace (the
# root manifest, the lockfile, and every path dependency) to resolve um-indexer.
#
#   docker build -f services/um-indexer/Dockerfile -t um-indexer:1 .
#
# No database is needed to build. The sqlx macros check queries against the committed offline data
# in `.sqlx`, which SQLX_OFFLINE forces them to use even if a DATABASE_URL happens to be set.

FROM rust:1-slim AS build

# pkg-config and libssl for the reqwest/rustls build chain; ca-certificates so the compiled binary
# has a trust store to copy forward.
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build
ENV SQLX_OFFLINE=true CARGO_TERM_COLOR=never

# Dependencies first, against stub sources, so an edit to this service does not rebuild the whole
# dependency graph. The stubs are replaced by the real sources in the next layer.
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates/um-models/Cargo.toml crates/um-models/
COPY crates/um-db/Cargo.toml crates/um-db/
COPY crates/um-auth/Cargo.toml crates/um-auth/
COPY crates/um-jobs/Cargo.toml crates/um-jobs/
COPY crates/um-config/Cargo.toml crates/um-config/
COPY crates/um-clients/Cargo.toml crates/um-clients/
COPY crates/um-rank/Cargo.toml crates/um-rank/
COPY crates/um-grab/Cargo.toml crates/um-grab/
COPY crates/um-collections/Cargo.toml crates/um-collections/
COPY crates/um-storage/Cargo.toml crates/um-storage/
COPY crates/um-library/Cargo.toml crates/um-library/
COPY services/um-indexer/Cargo.toml services/um-indexer/
COPY services/um-automation/Cargo.toml services/um-automation/
COPY services/um-media/Cargo.toml services/um-media/
COPY services/um-api/Cargo.toml services/um-api/
COPY frontend/um-web/Cargo.toml frontend/um-web/
COPY frontend/um-native/Cargo.toml frontend/um-native/
COPY tools/um-contract/Cargo.toml tools/um-contract/
COPY tools/um-seed/Cargo.toml tools/um-seed/
RUN set -eu; \
    for crate in crates/um-models crates/um-db crates/um-auth crates/um-jobs crates/um-config \
                  crates/um-clients crates/um-rank crates/um-grab crates/um-collections \
                  crates/um-storage crates/um-library; do \
      mkdir -p "$crate/src" && echo "" > "$crate/src/lib.rs"; \
    done; \
    for svc in services/um-indexer services/um-automation services/um-media services/um-api \
               frontend/um-web frontend/um-native tools/um-contract tools/um-seed; do \
      mkdir -p "$svc/src" && echo "fn main() {}" > "$svc/src/main.rs" && echo "" > "$svc/src/lib.rs"; \
    done; \
    cargo build --release -p um-indexer; \
    rm -rf crates services frontend tools

COPY .sqlx .sqlx
COPY migrations migrations
COPY crates crates
COPY services services
COPY frontend frontend
COPY tools tools
# Touch so cargo does not trust the stub build's timestamps for the real sources.
RUN find crates services frontend tools -name '*.rs' -exec touch {} + \
 && cargo build --release -p um-indexer \
 && strip target/release/um-indexer

FROM debian:trixie-slim AS runtime

RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# Runs unprivileged, as the uid that owns the database volume.
#
# 1001 is the app image's `nextjs` user, which owns `unified-db`. That is not a preference: the
# service opens the database read-only, but a WAL database is attached by reading and updating its
# `-shm` index, so the process needs write permission on the directory. Running as any other uid
# fails at startup with "attempt to write a readonly database". Override with `user:` in compose if
# the volume is ever chowned to something else.
USER 1001

COPY --from=build /build/target/release/um-indexer /usr/local/bin/um-indexer

# Matches DEFAULT_ADDR in main.rs. Override with UM_INDEXER_ADDR.
EXPOSE 8081
ENV DB_PATH=/data/unified.db \
    RUST_LOG=info

# The image has no shell tools worth adding for a probe, so the binary's own endpoint is checked
# with the one thing that is always present: the service itself is the only listener on 8081.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/um-indexer", "--health-check"]

ENTRYPOINT ["/usr/local/bin/um-indexer"]
