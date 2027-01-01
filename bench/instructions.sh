#!/usr/bin/env bash
# Count Ir (instructions read) for one more request on the same connection.
set -euo pipefail
export LC_ALL=C CARGO_INCREMENTAL=0
cd "$(dirname "$0")/.."

cases=(h1-small h1-large h1-upload h2-small h2-large h2-upload)
known_case() {
    local name
    for name in "${cases[@]}"; do
        if [[ $name == "$1" ]]; then return 0; fi
    done
    return 1
}
if (( $# > 1 )) || { (( $# == 1 )) && ! known_case "$1"; }; then
    echo "usage: bench/instructions.sh [one of ${cases[*]}]" >&2
    exit 2
fi
if ! command -v valgrind >/dev/null; then
    echo "valgrind is missing. Install Valgrind on Linux to count instructions." >&2
    exit 1
fi
if (( $# )) && ! command -v callgrind_annotate >/dev/null; then
    echo "callgrind_annotate is missing. Install the Valgrind tools." >&2
    exit 1
fi

target=${CARGO_TARGET_DIR:-target}
cargo build --offline --locked -j 2 -q --release --target-dir "$target" -p pitu-http --example instructions
program="$target/release/examples/instructions"
dir=$(mktemp -d "$target/instructions.XXXXXXXX")
trap 'rm -rf "$dir"' EXIT

profile() {
    local name=$1 engine=$2 count=$3 path=$4
    local check
    check=$(valgrind --tool=callgrind --quiet --callgrind-out-file="$path" \
        "$program" "$engine" "${name%-*}" "${name#*-}" "$count")
    if [[ $check != "$count requests checked" ]]; then
        echo "$engine $name did not check $count requests" >&2
        exit 1
    fi
}

measure() {
    local name=$1 short=100 long=500 engine count file
    local files=()
    for engine in pitu-http hyper; do
        for count in "$short" "$long"; do
            file="$dir/$name-$engine-$count"
            files+=("$file")
            profile "$name" "$engine" "$count" "$file"
        done
    done
    awk -v name="$name" -v requests=$((long - short)) '
        /^totals:/ && NF == 2 && $2 ~ /^[0-9]+$/ && !seen[FILENAME]++ { ir[++n] = $2 }
        END {
            ours = (ir[2] - ir[1]) / requests
            theirs = (ir[4] - ir[3]) / requests
            if (n != 4 || ours <= 0 || theirs <= 0) {
                print "Invalid instruction counts for " name > "/dev/stderr"
                exit 1
            }
            printf "%-12s %12.0f %12.0f %8.3f\n", name, ours, theirs, ours / theirs
        }' "${files[@]}" > "$dir/$name"
}

if (( $# )); then
    profile "$1" pitu-http 30 "$dir/profile"
    callgrind_annotate --auto=no --inclusive=no --show=Ir --sort=Ir --threshold=100 "$dir/profile" |
        awk '/file:function/ { functions = 1; next }
             functions && /^[[:space:]]*[0-9]/ && n < 25 { print; n++ }
             END { if (!n) exit 1 }'
    exit
fi

processors=$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN || echo 1)
failed=0
for ((i=0; i<${#cases[@]}; i+=processors)); do
    pids=()
    for name in "${cases[@]:i:processors}"; do
        measure "$name" &
        pids+=("$!")
    done
    for pid in "${pids[@]}"; do
        if ! wait "$pid"; then
            echo "A measurement failed. No table was produced." >&2
            failed=1
        fi
    done
done
if (( failed )); then exit 1; fi

printf '%-12s %12s %12s %8s\n' case pitu-http hyper ratio
for name in "${cases[@]}"; do
    cat "$dir/$name"
done
