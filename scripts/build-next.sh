#!/usr/bin/env bash
# Build a separate runnable directory without modifying desktop or service files.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/next-env.sh
cargo build --release --locked --workspace
dest="$PWD/build/linux-broadcast-next"
mkdir -p "$dest"
for binary in linux-broadcast-gtk linux-broadcastd linux-broadcastctl linux-broadcast-afx libbroadcast_workspace.so; do
    install -m755 "${CARGO_TARGET_DIR:-target}/release/$binary" "$dest/$binary.new"
    mv -f "$dest/$binary.new" "$dest/$binary"
done
printf 'To open Linux Broadcast Next, run\n"%s/linux-broadcast-gtk"\n' "$dest"
