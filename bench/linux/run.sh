#!/usr/bin/env bash
# Run every scenario with the documented method. Start it on the server, in the
# directory that holds the bench programs, and keep it running with tmux or nohup:
#
#   run.sh <address of this server> <user@address of the load generator> <directory for results>
#
# WARM_UP and DURATION, in seconds, shorten a trial run.
set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "usage: run.sh <listen address> <user@load generator> <results>" >&2
    exit 2
fi
listen=$1
load=$2
results=$3
method=(--warm-up "${WARM_UP:-30}" --duration "${DURATION:-60}")

ulimit -n 65536
mkdir -p "$results"

# Published results must not name the machines.
anonymous() {
    sed -e "s/${load//./\\.}/<load generator>/g" \
        -e "s/${load##*@}/<load generator>/g" \
        -e "s/${listen//./\\.}/<server>/g"
}

describe() {
    echo "processor: $(sed -n 's/^model name[[:space:]]*: //p' /proc/cpuinfo | head -n 1)"
    echo "processors: $(nproc)"
    awk '/^MemTotal/ { printf "memory: %d MiB\n", $2 / 1024 }' /proc/meminfo
    # shellcheck source=/dev/null
    echo "system: $(. /etc/os-release && echo "$PRETTY_NAME"), kernel $(uname -r)"
    sysctl net.core.somaxconn net.ipv4.ip_local_port_range net.ipv4.tcp_tw_reuse \
        net.ipv4.tcp_congestion_control
}
{
    echo "# server"
    describe
    echo "# load generator"
    # The function runs on the other machine.
    # shellcheck disable=SC2029
    ssh -o BatchMode=yes "$load" "$(declare -f describe); describe; oha --version"
    echo "# round trip between them"
    ping -c 20 -i 0.2 -q "${load##*@}" | tail -n 1
} 2>&1 | anonymous > "$results/machines.txt"

failed=0
scenario() {
    local name=$1 protocol=$2
    shift 2
    echo "$(date -u +%H:%M) $name $protocol"
    if ! ./bench "$name" "$protocol" --listen "$listen" "${method[@]}" "$@" 2>&1 |
        anonymous > "$results/$name-$protocol.txt"; then
        echo "  failed, see $results/$name-$protocol.txt" >&2
        failed=1
    fi
}

for protocol in h1 h2; do
    for name in throughput latency switch cross-check; do
        scenario "$name" "$protocol" --load-from "$load"
    done
    scenario memory "$protocol"
done
scenario handshakes h1 --load-from "$load"
scenario connections h2 --load-from "$load"
scenario sites h2 --load-from "$load"
scenario cold-start h1
exit "$failed"
