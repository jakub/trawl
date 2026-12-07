#!/usr/bin/env bash
set -euo pipefail

bench=${1:?usage: wal-bench-ceph-rbd.sh <wal_bench binary> <directory on the ceph-rbd volume>}
dir=${2:?usage: wal-bench-ceph-rbd.sh <wal_bench binary> <directory on the ceph-rbd volume>}
requests=${REQUESTS:-200}
rounds=${ROUNDS:-3}
warmup=${WARMUP:-5}
mkdir -p "$dir"

echo "commit:     ${COMMIT:-unknown}"
echo "node:       ${NODE_NAME:-unknown}"
echo "storage:    ${STORAGE_CLASS:-unknown}"
echo "directory:  $dir"
echo "filesystem: $(stat -f -c %T "$dir")"
echo "device:     $(awk -v d="$dir" '$2 == d || index(d, $2 "/") == 1 { m = $1 " " $2 " " $3 } END { print m }' /proc/mounts)"
echo "kernel:     $(uname -sr)"
echo "cpus:       $(nproc)"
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
p50_met=0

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
}' && p50_met=1
awk -v serial="$(field "$twelve" serial p99_ms)" -v batch="$(field "$twelve" batch p99_ms)" 'BEGIN {
  printf "12 services: batch p99 %.2f ms vs serial p99 %.2f ms (fallback bar: batch no worse than serial = %s)\n", batch, serial, (batch <= serial ? "yes" : "no")
  exit !(batch <= serial)
}' && p99_met=1 || p99_met=0

if ((p50_met)); then
  echo "bar met: p50 ratio at or under 50%"
elif ((p99_met)); then
  echo "bar met: p99 fallback (batch p99 no worse than serial p99), per the owner's ruling"
else
  echo "no bar met: p50 ratio over 50% and batch p99 worse than serial p99"
  status=1
fi

exit "$status"
