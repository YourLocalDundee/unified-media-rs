# um-media container.
#
# Built from the workspace root, not from this directory: cargo needs the whole workspace (the
# root manifest, the lockfile, and every path dependency) to resolve um-media.
#
#   docker build -f services/um-media/Dockerfile -t um-media:1 .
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
    cargo build --release -p um-media; \
    rm -rf crates services frontend tools

COPY .sqlx .sqlx
COPY migrations migrations
COPY crates crates
COPY services services
COPY frontend frontend
COPY tools tools
# Touch so cargo does not trust the stub build's timestamps for the real sources.
RUN find crates services frontend tools -name '*.rs' -exec touch {} + \
 && cargo build --release -p um-media \
 && strip target/release/um-media

FROM debian:trixie-slim AS runtime

# Unlike the other services, this one shells out. ffmpeg brings both binaries this needs — ffmpeg
# for the transcode and ffprobe for the stream probe — and it is the
# same package the app image installs, so both sides run the same encoder during the cutover.
# --no-install-recommends leaves out ffmpeg's VA-API drivers, so the Intel one is named here, as
# the app image does; without it the VAAPI tier fails on the first file that needs a re-encode.
# It is most of the image size, and there is no way around it: the alternative is a static build
# with a different codec set to the one the old app was validated against.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates ffmpeg intel-media-va-driver \
 && rm -rf /var/lib/apt/lists/*

# Runs unprivileged, as the uid that owns the database volume.
#
# 1001 is the app image's `nextjs` user, which owns `unified-db`. That is not a preference: even
# read-only, a WAL database is attached by reading and updating its `-shm` index, so the process
# needs write permission on the directory. Running as any other uid fails at startup with "attempt
# to write a readonly database". Override with `user:` in compose if the volume is ever chowned to
# something else.
#
# Whether the database itself is opened read-only depends on the deployment: serving playback only
# reads, but the subtitle jobs write `subtitle_wants` and `job_runs`, so setting
# OPENSUBTITLES_API_KEY turns this into a service that writes. The startup log says which it did.
#
# Two more things this uid has to reach, which um-indexer's does not:
#
#   * The transcode cache at TRANSCODE_CACHE, which it writes constantly. Give it a named volume
#     rather than the container's writable layer, or every restart re-transcodes everything.
#   * /dev/dri/renderD128, for the VAAPI tier. The device is bind-mounted with `devices:` and is
#     group-owned by `render`, so the container needs that gid in `group_add`. Without it ffmpeg
#     exits non-zero the first time a file needs a full re-encode — which is not at startup, so
#     the service comes up looking healthy and only fails on the first HEVC file somebody plays.
#     A per-request `?hw=software` is the way to play something without the device; it comes from
#     the Hardware Acceleration playback preference and reaches only the manifest request.
# The Intel media driver: VA-API hardware transcoding on minime (Alder Lake N, Gen12). Without
# LIBVA_DRIVER_NAME libva probes every driver and can fail silently in a headless container.
ENV LIBVA_DRIVER_NAME=iHD
USER 1001

COPY --from=build /build/target/release/um-media /usr/local/bin/um-media

# Matches DEFAULT_ADDR in main.rs. Override with UM_MEDIA_ADDR.
EXPOSE 8083
ENV DB_PATH=/data/unified.db \
    TRANSCODE_CACHE=/cache/transcode \
    RUST_LOG=info

# The binary's own endpoint, probed by the binary. This image does have a shell, unlike the other
# two, but the probe stays the same shape so all three services report health the same way.
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
  CMD ["/usr/local/bin/um-media", "--health-check"]

ENTRYPOINT ["/usr/local/bin/um-media"]
