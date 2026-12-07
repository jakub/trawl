#!/usr/bin/env bash
set -euo pipefail

dir=${1:?usage: wal-bench-local.sh <directory on the disk under test>}
requests=${REQUESTS:-200}
rounds=${ROUNDS:-3}
warmup=${WARMUP:-5}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"

cargo build --release -p trawl-server --example wal_bench >&2
bench=${CARGO_TARGET_DIR:-$repo/target}/release/examples/wal_bench

load1() { cut -d' ' -f1 /proc/loadavg; }

quiet() {
  awk -v l1="$(load1)" 'BEGIN { exit !(l1 < 3) }' && ! pgrep -x 'cargo|rustc|clippy-driver' >/dev/null
}

sync
waited=0
while :; do
  until quiet; do
    if ((waited >= 1200)); then
      echo "box never went quiet: load1 $(load1) after ${waited}s" >&2
      pgrep -a -x 'cargo|rustc|clippy-driver' >&2 || true
      exit 1
    fi
    sleep 10
    waited=$((waited + 10))
  done
  sleep 10
  waited=$((waited + 10))
  if quiet; then
    start_load1=$(load1)
    break
  fi
done

echo "commit:     $(git rev-parse HEAD)"
echo "directory:  $dir"
echo "filesystem: $(stat -f -c %T "$dir")"
echo "kernel:     $(uname -sr)"
echo "cpus:       $(nproc)"
echo "load1:      $start_load1 at measurement start, waited ${waited}s for quiet"
echo "requests:   $requests per writer per run, $warmup unrecorded warm-up, $rounds rounds with alternating mode order"
echo

one=$("$bench" --dir "$dir" --services 1 --writers 4 --requests "$requests" --events-per-group 100 --warmup "$warmup" --rounds "$rounds")
echo "$one"
echo
twelve=$("$bench" --dir "$dir" --services 12 --writers 4 --requests "$requests" --events-per-group 100 --warmup "$warmup" --rounds "$rounds")
echo "$twelve"
echo

field() {
  grep "^mode=$2 " <<<"$1" | sed -E "s/.* $3=([0-9.]+).*/\1/"
}

status=0

awk -v serial="$(field "$one" serial p50_ms)" -v batch="$(field "$one" batch p50_ms)" 'BEGIN {
  pct = 100 * batch / serial
  printf "1 service (identical code paths): batch p50 %.2f ms / serial p50 %.2f ms = %.1f%% (valid between 67%% and 150%%)\n", batch, serial, pct
  print (pct >= 67 && pct <= 150 ? "VALID" : "INVALID (identical code paths differ)")
  exit !(pct >= 67 && pct <= 150)
}' || status=1
awk -v serial="$(field "$twelve" serial p50_ms)" -v batch="$(field "$twelve" batch p50_ms)" 'BEGIN {
  pct = 100 * batch / serial
  printf "12 services: batch p50 %.2f ms / serial p50 %.2f ms = %.1f%% (limit 50%%)\n", batch, serial, pct
  print (pct <= 50 ? "PASS" : "FAIL")
  exit !(pct <= 50)
}' || status=1
awk -v serial="$(field "$twelve" serial p99_ms)" -v batch="$(field "$twelve" batch p99_ms)" 'BEGIN {
  printf "12 services: batch p99 %.2f ms vs serial p99 %.2f ms (information: batch no worse than serial = %s)\n", batch, serial, (batch <= serial ? "yes" : "no")
}'

exit "$status"
