#!/bin/bash
# Processor time by function and the number of system calls: profile.sh <server> <cell>
set -euo pipefail
cd "$(dirname "$0")"
python3 -c "import run; run.prepare(); run.start('$1')"
IFS=: read -r proto size connections streams <<< "$2"
ulimit -n 65536
out=$(mktemp -d)
taskset -c 1 ./https-load load proto="$proto" size="$size" c="$connections" m="$streams" warm=2 for=20 > "$out/load.json" &
sleep 4
processes=$(paste -sd, /sys/fs/cgroup/system.slice/pitu-bench-web.service/cgroup.procs)
perf record -q -F 1999 -p "$processes" -o "$out/perf.data" -- sleep 8 > /dev/null
perf trace -s -p "$processes" -o "$out/calls.txt" -- sleep 3
wait
echo "== $1 $2"
cat "$out/load.json" "$out/calls.txt"
perf report -i "$out/perf.data" --sort dso,symbol 2> /dev/null | grep -E '^ +[0-9]' || true
rm -r "$out"
