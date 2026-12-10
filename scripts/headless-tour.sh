#!/usr/bin/env bash
# Run a screenshot tour inside an isolated headless mutter + private D-Bus session.
# Usage: scripts/headless-tour.sh <out-dir> [WxH]
#   default                 mock-mode page tour (src/tour.rs `run`)
#   AMLITE_TOUR_SIGNIN=1    sign-in flow (with AMLITE_MOCK_ARGS=--no-token)
#   AMLITE_TOUR_CLICKS=1    click tour with real pointer events (mock engine)
#   AMLITE_TOUR_REAL=1      click tour against the real account in XDG_*_HOME (engine dry-run:
#                           playback/queue commands are logged, never sent)
set -euo pipefail
OUT=${1:?out dir}; SIZE=${2:-1280x800}
BIN="$(cd "$(dirname "$0")/.." && pwd)/target/debug/amlite"
MOCK=--mock; LIMIT=${TOUR_TIMEOUT:-90}
if [ -n "${AMLITE_TOUR_REAL:-}" ]; then MOCK=; LIMIT=${TOUR_TIMEOUT:-400}; fi
mkdir -p "$OUT"
export AMLITE_TOUR="$OUT" AMLITE_TOUR_SIGNIN="${AMLITE_TOUR_SIGNIN:-}" AMLITE_MOCK_ARGS="${AMLITE_MOCK_ARGS:-}"
export AMLITE_TOUR_CLICKS="${AMLITE_TOUR_CLICKS:-}" AMLITE_TOUR_REAL="${AMLITE_TOUR_REAL:-}"
exec dbus-run-session -- bash -c '
  RT=$(mktemp -d); export XDG_RUNTIME_DIR=$RT
  mutter --headless --virtual-monitor '"$SIZE"' --wayland --no-x11 --wayland-display amlite-tour >"$RT/mutter.log" 2>&1 &
  M=$!
  for i in $(seq 50); do [ -S "$RT/amlite-tour" ] && break; sleep 0.1; done
  WAYLAND_DISPLAY=amlite-tour GDK_BACKEND=wayland timeout '"$LIMIT"' "'"$BIN"'" '"$MOCK"' 2>&1 | grep -E "^\[(tour|toast)\]|panicked|CRITICAL|ERROR" || true
  kill $M 2>/dev/null; rm -rf "$RT"
'
