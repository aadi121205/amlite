#!/usr/bin/env bash
# Measure how heavy a running amlite is: memory (PSS/RSS/swap), CPU, threads and disk I/O
# of the UI and the playback engine (plus any engine child processes), sampled over time.
# Usage: scripts/measure.sh [seconds=60] [interval=2]
# PSS splits shared pages fairly between processes, so UI + engine PSS is the app's real
# share of RAM. CPU % is of one core.
set -euo pipefail
DUR=${1:-60}; INT=${2:-2}
HZ=$(getconf CLK_TCK)

ui=$(pgrep -x amlite | head -1 || true)
[ -n "$ui" ] || { echo "amlite is not running"; exit 1; }
# the engine is the UI's python child running engine.py
engine=$(pgrep -P "$ui" -f "engine\.py" | head -1 || true)

# all pids of a role: the process and its descendants (the UI's own tree excludes the engine)
tree() { local p=$1; echo "$p"; for c in $(pgrep -P "$p" 2>/dev/null); do [ "$c" = "${engine:-}" ] || tree "$c"; done; }
kb() { awk -v k="$2:" '$1==k {s+=$2} END {print s+0}' $(for p in $1; do echo /proc/$p/smaps_rollup; done) 2>/dev/null; }
ticks() { local s=0; for p in $1; do [ -r /proc/$p/stat ] && s=$((s + $(awk '{print $14+$15}' /proc/$p/stat))); done; echo $s; }
threads() { local s=0; for p in $1; do [ -r /proc/$p/status ] && s=$((s + $(awk '/^Threads:/ {print $2}' /proc/$p/status))); done; echo $s; }
io() { local s=0; for p in $1; do [ -r /proc/$p/io ] && s=$((s + $(awk '/^(read|write)_bytes:/ {s+=$2} END {print s+0}' /proc/$p/io))); done; echo $s; }

status=$(busctl --user get-property org.mpris.MediaPlayer2.amlite /org/mpris/MediaPlayer2 \
         org.mpris.MediaPlayer2.Player PlaybackStatus 2>/dev/null | awk '{print $2}' | tr -d '"' || true)
echo "amlite: UI pid $ui, engine pid ${engine:-none}, playback: ${status:-unknown}; sampling ${DUR}s every ${INT}s"
printf '%-6s %10s %10s %8s %8s\n' "t(s)" "UI PSS MB" "eng PSS MB" "UI CPU%" "eng CPU%"

UI=$(tree "$ui"); EN=$([ -n "$engine" ] && tree "$engine" || true)
u0=$(ticks "$UI"); e0=$(ticks "$EN"); io0=$(( $(io "$UI") + $(io "$EN") ))
first_u=$u0; first_e=$e0
declare -a upss epss ucpu ecpu
t=0
while [ "$t" -lt "$DUR" ]; do
  sleep "$INT"; t=$((t + INT))
  UI=$(tree "$ui"); EN=$([ -n "$engine" ] && tree "$engine" || true)
  u1=$(ticks "$UI"); e1=$(ticks "$EN")
  up=$(kb "$UI" Pss); ep=$(kb "$EN" Pss)
  uc=$(awk -v d=$((u1-u0)) -v hz="$HZ" -v i="$INT" 'BEGIN {printf "%.1f", 100*d/hz/i}')
  ec=$(awk -v d=$((e1-e0)) -v hz="$HZ" -v i="$INT" 'BEGIN {printf "%.1f", 100*d/hz/i}')
  printf '%-6s %10.1f %10.1f %8s %8s\n' "$t" "$(awk -v k="$up" 'BEGIN {print k/1024}')" "$(awk -v k="$ep" 'BEGIN {print k/1024}')" "$uc" "$ec"
  upss+=("$up"); epss+=("$ep"); ucpu+=("$uc"); ecpu+=("$ec")
  u0=$u1; e0=$e1
done

stats() { printf '%s\n' "$@" | sort -n | awk '{a[NR]=$1; s+=$1} END {printf "avg %.1f  min %.1f  max %.1f", s/NR, a[1], a[NR]}'; }
mb() { printf '%s\n' "$@" | awk '{printf "%.1f\n", $1/1024}'; }
io1=$(( $(io "$UI") + $(io "$EN") ))
echo
echo "── summary over ${DUR}s ──"
echo "UI memory (PSS MB):      $(stats $(mb "${upss[@]}"))"
echo "Engine memory (PSS MB):  $(stats $(mb "${epss[@]}"))"
tot=(); for i in "${!upss[@]}"; do tot+=($(( upss[i] + epss[i] ))); done
echo "Total memory (PSS MB):   $(stats $(mb "${tot[@]}"))"
mbk() { awk -v k="$1" 'BEGIN {printf "%.0f", k/1024}'; }
echo "UI RSS / swap (MB):      $(mbk "$(kb "$UI" Rss)") / $(mbk "$(kb "$UI" Swap)")"
echo "Engine RSS / swap (MB):  $(mbk "$(kb "$EN" Rss)") / $(mbk "$(kb "$EN" Swap)")"
echo "UI CPU (% of a core):    $(stats "${ucpu[@]}")"
echo "Engine CPU (% of a core): $(stats "${ecpu[@]}")"
awk -v u=$((u0-first_u)) -v e=$((e0-first_e)) -v hz="$HZ" -v d="$DUR" \
  'BEGIN {printf "Total CPU time:          %.1f s in %d s (%.1f%% of one core on average)\n", (u+e)/hz, d, 100*(u+e)/hz/d}'
echo "Threads:                 UI $(threads "$UI"), engine $(threads "$EN")"
echo "Processes:               $(echo $UI $EN | wc -w)"
echo "Disk I/O in the window:  $(( (io1 - io0) / 1024 )) KB"
