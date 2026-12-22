#!/bin/bash
# Measures the window's start, memory and processor use. Linux only; about 25 s.
#   cargo build --release && scripts/measure-window.sh [folder with both programs]
# The window has to be visible: a hidden one does not draw. Do not touch it, and
# compare builds on the same screen size.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
programs=$(realpath "${1:-$root/target/release}")
dir=$(mktemp -d)
export MUSTERCODE_DIR=$dir SHELL=/bin/sh
unset MUSTERCODE_SESSION
window=
m() { timeout 20 "$programs/mustercode" "$@"; }
trap 'kill $window 2>/dev/null || true; m daemon stop || true; rm -r "$dir"' EXIT
echo 'notifications = false' >"$dir/config.toml"

row() { printf '%-34s %s\n' "$1" "$2"; }
cpu() { awk '{print ($14 + $15) * 10}' "/proc/$window/stat"; }
memory() { awk '/^Pss_Anon:/ {printf "%.1f MB", $2 / 1024}' "/proc/$window/smaps_rollup"; }
total() { awk '/^Pss:/ {printf "%.1f MB", $2 / 1024}' "/proc/$window/smaps_rollup"; }

for _ in 1 2 3; do m new -d --cwd "$root" -- sh >/dev/null; done
row "Program size" "$(($(stat -c %s "$programs/mustercode-window") / 1048576)) MB"

# Drawing gives the first terminal its real size.
start=$(date +%s%N)
"$programs/mustercode-window" 2>"$dir/errors" &
window=$!
for _ in $(seq 200); do
    kill -0 $window || { cat "$dir/errors"; exit 1; }
    m send 1 $'clear; stty size\r'
    sleep 0.02
    m read 1 | grep -qE '^[0-9]+ [0-9]+$' && ! m read 1 | grep -q '^30 100$' && break
done
row "Start until the first drawing" "about $((($(date +%s%N) - start) / 1000000)) ms"

sleep 3
row "Memory of its own" "$(memory)"
row "Memory, with its share of libraries" "$(total)"
before=$(cpu)
sleep 4
row "Processor time in 4 s of nothing" "$(($(cpu) - before)) ms"

before=$(cpu)
m send 1 $'i=0; while [ $i -lt 400 ]; do echo "line $i of output"; i=$((i+1)); sleep 0.01; done\r'
sleep 5
row "Processor time in 5 s of output" "$(($(cpu) - before)) ms"
row "Memory of its own after that" "$(memory)"
