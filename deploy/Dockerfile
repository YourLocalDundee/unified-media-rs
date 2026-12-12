# Runtime images for the five services, built from the binaries deploy/build.sh collects in
# deploy/dist. One file, one target per service: `docker build --target api …`.
#
# Everything runs as uid 1001, the user that owns the database volume (the old app's `nextjs`).
# Even a read-only SQLite connection in WAL mode has to update the `-shm` index, so any other uid
# fails at start-up with "attempt to write a readonly database".

FROM debian:trixie-slim AS base
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*
ENV DB_PATH=/data/unified.db RUST_LOG=info
USER 1001

# Every service that scans the library (the API's Rescan button, the job runner's library-scan)
# measures each new file with ffprobe; without it nothing new is ever added.
FROM debian:trixie-slim AS probe
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates ffmpeg \
 && rm -rf /var/lib/apt/lists/*
ENV DB_PATH=/data/unified.db RUST_LOG=info
USER 1001

FROM probe AS api
COPY dist/bin/um-api /usr/local/bin/um-api
EXPOSE 8084
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/usr/local/bin/um-api", "--health-check"]
ENTRYPOINT ["/usr/local/bin/um-api"]

FROM base AS indexer
COPY dist/bin/um-indexer /usr/local/bin/um-indexer
EXPOSE 8081
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/usr/local/bin/um-indexer", "--health-check"]
ENTRYPOINT ["/usr/local/bin/um-indexer"]

FROM probe AS automation
COPY dist/bin/um-automation /usr/local/bin/um-automation
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/usr/local/bin/um-automation", "--health-check"]
ENTRYPOINT ["/usr/local/bin/um-automation"]

FROM base AS web
COPY dist/bin/um-web /usr/local/bin/um-web
COPY dist/site /site
ENV LEPTOS_SITE_ROOT=/site LEPTOS_SITE_ADDR=0.0.0.0:3000 LEPTOS_OUTPUT_NAME=um-web
EXPOSE 3000
ENTRYPOINT ["/usr/local/bin/um-web"]

# The one service that shells out: ffmpeg and ffprobe, and the Intel VA-API driver that
# --no-install-recommends would otherwise leave out (see services/um-media/Dockerfile).
FROM debian:trixie-slim AS media
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates ffmpeg intel-media-va-driver \
 && rm -rf /var/lib/apt/lists/*
# A new named volume takes this folder's owner, so it has to be the service's user before the first run.
RUN mkdir -p /cache/transcode && chown 1001 /cache/transcode
ENV DB_PATH=/data/unified.db RUST_LOG=info TRANSCODE_CACHE=/cache/transcode LIBVA_DRIVER_NAME=iHD
USER 1001
COPY dist/bin/um-media /usr/local/bin/um-media
EXPOSE 8083
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 CMD ["/usr/local/bin/um-media", "--health-check"]
ENTRYPOINT ["/usr/local/bin/um-media"]
