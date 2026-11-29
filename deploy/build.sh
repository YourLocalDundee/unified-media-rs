#!/bin/sh
# Build the release binaries and the web app's site in the build containers, collect them in
# deploy/dist, and build the runtime images from that.
#
# The images are built from binaries, not from source: the host has no cargo, the cargo cache is
# a mounted volume, and a from-source image build would fetch every crate again. The build image
# and the runtime image are both Debian trixie, so the binaries run as built.
#
#   deploy/build.sh            build everything
#   deploy/build.sh images     only rebuild the images from what is already in deploy/dist
set -eu
REPO=$(cd "$(dirname "$0")/.." && pwd)
WORK=${UM_WORK:-/home/joe/unified-media-work}
cd "$REPO"

run() {
  image=$1
  shift
  docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cargo -e SQLX_OFFLINE=true \
    -v "$WORK/.cargo-home:/cargo" -v "$REPO:/w" -w /w "$image" sh -c "$*"
}

if [ "${1:-all}" != "images" ]; then
  df -h / | tail -1
  run unified-media-build:1 "cargo build --offline --release -p um-api -p um-media -p um-automation -p um-indexer"
  run unified-media-build:2 "cargo leptos build --release"
  rm -rf deploy/dist
  mkdir -p deploy/dist/bin
  for b in um-api um-media um-automation um-indexer um-web; do
    cp "target/release/$b" deploy/dist/bin/
  done
  cp -r target/site deploy/dist/site
  # Release builds leave their own caches; only the binaries and the site are needed again.
  rm -rf target/release/incremental target/front/release/incremental 2>/dev/null || true
fi

for target in api web media automation indexer; do
  docker build -q -f deploy/Dockerfile --target "$target" -t "um-$target:live" deploy
done
docker images --format '{{.Repository}}:{{.Tag}} {{.Size}}' | grep '^um-.*:live'
