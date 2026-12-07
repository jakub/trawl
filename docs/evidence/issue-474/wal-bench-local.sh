#!/usr/bin/env bash
set -euo pipefail

dir=${1:?usage: wal-bench-local.sh <directory on the disk under test>}
requests=${REQUESTS:-200}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
repo=$(git -C "$(dirname "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)
cd "$repo"

cargo build --release -p trawl-server --example wal_bench >&2
bench=${CARGO_TARGET_DIR:-$repo/target}/release/examples/wal_bench

echo "commit:     $(git rev-parse HEAD)"
echo "directory:  $dir"
echo "filesystem: $(stat -f -c %T "$dir")"
echo "kernel:     $(uname -sr)"
echo "cpus:       $(nproc)"
echo "requests:   $requests per writer per run"
echo

single=$("$bench" --dir "$dir" --services 1 --writers 4 --requests "$requests" --events 100)
echo "$single"
twelve=$("$bench" --dir "$dir" --services 12 --writers 4 --requests "$requests" --events 100)
echo "$twelve"
echo

p50() {
  grep "^mode=$1 " <<<"$twelve" | sed -E 's/.* p50_ms=([0-9.]+) .*/\1/'
}
serial=$(p50 serial)
batch=$(p50 batch)
awk -v serial="$serial" -v batch="$batch" 'BEGIN {
  pct = 100 * batch / serial
  printf "12 services: batch p50 %.2f ms / serial p50 %.2f ms = %.1f%% (limit 50%%)\n", batch, serial, pct
  print (pct <= 50 ? "PASS" : "FAIL")
}'
