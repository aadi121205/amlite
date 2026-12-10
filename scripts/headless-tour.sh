#!/usr/bin/env bash
# Run the mock-mode screenshot tour inside an isolated headless mutter + private D-Bus session.
# Usage: scripts/headless-tour.sh <out-dir> [WxH]
set -euo pipefail
OUT=${1:?out dir}; SIZE=${2:-1280x800}
BIN="$(cd "$(dirname "$0")/.." && pwd)/target/debug/amlite"
mkdir -p "$OUT"
exec dbus-run-session -- bash -c '
  RT=$(mktemp -d); export XDG_RUNTIME_DIR=$RT
  mutter --headless --virtual-monitor '"$SIZE"' --wayland --no-x11 --wayland-display amlite-tour >"$RT/mutter.log" 2>&1 &
  M=$!
  for i in $(seq 50); do [ -S "$RT/amlite-tour" ] && break; sleep 0.1; done
  WAYLAND_DISPLAY=amlite-tour GDK_BACKEND=wayland AMLITE_TOUR="'"$OUT"'" AMLITE_TOUR_SIGNIN="'"${AMLITE_TOUR_SIGNIN:-}"'" AMLITE_MOCK_ARGS="'"${AMLITE_MOCK_ARGS:-}"'" timeout 90 "'"$BIN"'" --mock 2>&1 | grep -E "^\[tour\]|panicked|CRITICAL|ERROR" || true
  kill $M 2>/dev/null; rm -rf "$RT"
'
