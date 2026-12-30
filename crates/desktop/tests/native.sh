#!/usr/bin/env bash
# Run widget tests on an isolated X server and bus without starting an audio service.
set -euo pipefail
cd "$(dirname "$0")/../../.."
mkdir -p build
session=$(mktemp -d "$PWD/build/desktop-test.XXXXXXXX")
trap 'rm -rf -- "$session"' EXIT
cat > "$session/session.conf" <<'BUS'
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
    <allow own="*"/>
  </policy>
</busconfig>
BUS
export XDG_RUNTIME_DIR="$session" XDG_CONFIG_HOME="$session/config"
export XDG_STATE_HOME="$session/state" XDG_CACHE_HOME="$session/cache"
export GTK_A11Y=none GDK_BACKEND=x11 GSK_RENDERER=cairo GIO_USE_VFS=local
unset WAYLAND_DISPLAY
xvfb-run -a dbus-run-session --config-file="$session/session.conf" -- \
    cargo test -p broadcast-desktop -- --include-ignored
