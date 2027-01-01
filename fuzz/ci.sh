#!/usr/bin/env bash
# Builds every fuzz target once and runs a share of them, each for a minute and as many at a time as there
# are processors.
#
#   fuzz/ci.sh <part> <parts>
#
# The targets come from fuzz_targets/, so a new one runs here by itself.
set -Eeuo pipefail
cd "$(dirname "$0")/.."

part=$1 parts=$2
logs=$(mktemp -d)

run() {
    local target=$1
    mkdir -p "fuzz/corpus/$target"
    if cargo +nightly fuzz run "$target" "fuzz/corpus/$target" "fuzz/seeds/$target" \
        -- -max_total_time=60 -max_len=2048 >"$logs/$target" 2>&1 && grep -q '^Done ' "$logs/$target"; then
        echo "ok      $target: $(grep '^Done ' "$logs/$target")"
    else
        # The input that broke it stands at the end.
        sed "s/^/$target: /" "$logs/$target" | tail -n 200
        echo "FAILED  $target"
        return 1
    fi
}
export -f run
export logs

cargo +nightly fuzz build

targets=()
number=0
for file in fuzz/fuzz_targets/*.rs; do
    if ((number++ % parts == part - 1)); then
        targets+=("$(basename "$file" .rs)")
    fi
done
echo "Part $part of $parts runs ${#targets[@]} of $number targets"
((${#targets[@]} > 0))
printf '%s\n' "${targets[@]}" | xargs -P "$(nproc)" -I '{}' bash -c 'run "$1"' run '{}'
