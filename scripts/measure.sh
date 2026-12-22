#!/bin/bash
# Measures the daemon's memory, speed and size. Linux only; takes about 25 s.
#   cargo build --release && scripts/measure.sh [program]
# Compare two builds on the same, otherwise idle, machine.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
program=$(realpath "${1:-$root/target/release/mustercode}")
dir=$(mktemp -d)
export MUSTERCODE_DIR=$dir SHELL=/bin/sh
unset MUSTERCODE_SESSION
m() { timeout 60 "$program" "$@"; }
trap 'm daemon stop || true; rm -r "$dir"' EXIT

now() { date +%s%N; }
since() { echo $((($(now) - $1) / 1000000)); }
memory() { awk '/^Private_Dirty:/ {printf "%.1f MB", $2 / 1024}' "/proc/$pid/smaps_rollup"; }
cpu() { awk '{print ($14 + $15) * 10}' "/proc/$pid/stat"; }
until_shows() { until m read "$1" | grep -q "$2"; do sleep 0.01; done; }
row() { printf '%-34s %s\n' "$1" "$2"; }

# Real text, because repeated text compresses far too well.
find "$root/crates" "$root/spikes" -name target -prune -o -name '*.rs' -exec cat {} + |
    cut -c1-99 >"$dir/code"
while [ "$(wc -l <"$dir/code")" -lt 11000 ]; do cp "$dir/code" "$dir/more"; cat "$dir/more" >>"$dir/code"; done
seq 1 6000000 >"$dir/lines"

start=$(now)
m daemon start
row "Start the daemon" "$(since "$start") ms"
pid=$(pgrep -f "^$program daemon run" | tail -1)
sleep 1
row "Empty daemon" "$(memory)"
for _ in $(seq 20); do m new -d --cwd "$dir" -- sh >/dev/null; done
sleep 2.5
row "20 idle shells" "$(memory)"
for id in $(seq 10); do m send "$id" "cat code; echo over\$((1+1))"$'\r'; done
for id in $(seq 10); do until_shows "$id" over2; done
sleep 2.5
row "10 of them with 10,000+ lines" "$(memory)"
for id in $(seq 10); do m close "$id"; done
sleep 4
row "Those 10 closed" "$(memory)"
before=$(cpu)
start=$(now)
m send 11 "cat lines; echo over\$((1+1))"$'\r'
until_shows 11 over2
row "Print 6 million short lines" "$(since "$start") ms, $(($(cpu) - before)) ms of processor time"
before=$(cpu)
sleep 3
row "Processor time while idle for 3 s" "$(($(cpu) - before)) ms"
row "Program size" "$(($(stat -c %s "$program") / 1024)) kB"
