#!/usr/bin/env bash
# Builds the leak test and runs it in its own X11 display, window manager and D-Bus session.
# usage: linux.sh --chrome <path> [--unprotected] [--json <file>] [-- <more Chrome flags>]
# Needs Xvfb, openbox, xdpyinfo, xsetroot, dbus-run-session and at-spi2-core.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cargo build --release --manifest-path "$root/crates/leaktest/Cargo.toml"
program="${CARGO_TARGET_DIR:-$root/target}/release/leaktest"

export DISPLAY=:85 XDG_SESSION_TYPE=x11
unset WAYLAND_DISPLAY
if xdpyinfo >/dev/null 2>&1; then
  echo "Display $DISPLAY is already in use" >&2
  exit 2
fi
trap 'kill $(jobs -p) 2>/dev/null || true' EXIT
Xvfb "$DISPLAY" -screen 0 1920x1080x24 -nolisten tcp -noreset >/dev/null 2>&1 &
# Any colour that no cover has, so a cover over the desktop counts as covering something.
until xsetroot -solid '#5b7083' 2>/dev/null; do
  kill -0 $! 2>/dev/null || { echo "Xvfb could not start on $DISPLAY" >&2; exit 2; }
  sleep 0.1
done
openbox >/dev/null 2>&1 &

# The D-Bus services print a lot, so only the test itself keeps its error output.
dbus-run-session -- bash -c 'exec "$@" 2>&3' bash "$program" "$@" 3>&2 2>/dev/null
