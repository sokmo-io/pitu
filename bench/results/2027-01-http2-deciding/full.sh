#!/bin/bash
# The whole run of plan.md, beside the scripts of bench/https and the files of bench/servers:
#
#   systemd-run --unit=deciding ./full.sh pitu-<name> two      a server with two processors
#   systemd-run --unit=deciding --setenv=LOAD=<user@machine with the load> \
#       --setenv=SELF=<private address of this server> ./full.sh pitu-<name> small
#   systemd-run --unit=deciding ./full.sh pitu-<name> trial    one round of `two`, never counted
#
# After a stop, the same command goes on. A step that was cut off starts again from its beginning,
# and its rows stay in <file>.cut-<n>. A step that failed is not run again.
#
# Time, from the trial. Repeated runs are in it, about one in ten there:
#
#   check     4 cells x 2 x 27 s                                                      4 min
#   full      9 cells x 40 x 3 x (1.5 + 3) s, 5 with 1,000 connections x (6.1 + 3)  172 min
#   rate      4 cells x 40 x 3 x (1.5 + 5) s, 1 with 1,000 connections x (6.1 + 5)   88 min
#   mix       40 x 3 x 8 s                                                           16 min
#   line      2 cells x 20 x 3 x (2.5 + 5 + 15) s, 1 x 40                            84 min
#   reload    20 x 3 x 2 cells x 2 (without and with reloads) x 24 s                127 min
#   memory    3 passes with nginx x 53 min, 3 without x 30 min                      250 min
#   rate 2    the same 5 cells x 80 x 2, without nginx                              118 min
#   mix 2     80 x 2 x 8 s                                                           21 min
#   two       880 min, about 15 hours
#
#   small     4 cells x 20 x 3 x 28 s, 1 x 40                                       168 min
#             3 cells x 12 x 3 x 28 s with the usual limit of TCP                     50 min
#   small     218 min, about 3.5 hours
#
# A pass of memory: 5 busy cases x 129 s, 2 slow x about 130, 2 quiet x 12, 400 sites 5. A busy case
# that is not steady after 60 seconds adds 245 s. If all of them do, `two` takes 5 hours more.
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
build=$1 mode=$2
[ -x "$build" ] || { echo "there is no program $build"; exit 1; }
hyper=$build:hyper own=$build:pitu-http

case $mode in
    two) out=results full=40 more=80 line=20 passes=6 reloads=20 ;;
    trial) out=trial full=1 more=1 line=1 passes=1 reloads=1 ;;
    small) out=results; : "${LOAD:?}" "${SELF:?}" ;;
    *) echo "two, small or trial"; exit 1 ;;
esac
mkdir -p "$out/done"

# The same files from the first step to the last.
if [ -e "$out/files.sha256" ]; then
    sha256sum --quiet -c "$out/files.sha256" || { echo "a file changed since the start"; exit 1; }
    [ "$(cat "$out/build.txt")" = "$build" ] || { echo "the run began with another program"; exit 1; }
else
    echo "$build" > "$out/build.txt"
    sha256sum "$build" https-load ./*.py ./*.sh ./*.conf ./*.toml > "$out/files.sha256"
    { grep PRETTY_NAME /etc/os-release; uname -r; nproc; grep -m1 "model name" /proc/cpuinfo
      grep MemTotal /proc/meminfo
      sysctl net.ipv4.tcp_rmem net.ipv4.tcp_wmem net.ipv4.tcp_mem net.core.rmem_max net.ipv4.tcp_congestion_control; /usr/sbin/nginx -v; "./$build" --version; } > "$out/machine.txt" 2>&1
fi

# step <file> <command>: the command writes its rows to that file.
step() {
    local file=$1 name n=1
    shift
    name=${file//\//-}
    # An empty mark is from a stop while it was written.
    [ -s "$out/done/$name" ] && return
    systemctl stop 'pitu-bench-*' 2> /dev/null
    if [ -e "$out/$file" ]; then
        while [ -e "$out/$file.cut-$n" ]; do n=$((n + 1)); done
        # With the old rows in its way, the step would add to them.
        mv "$out/$file" "$out/$file.cut-$n" || exit 1
        echo "$(date -u +%FT%TZ) $file was cut off" >> "$out/stops.txt"
    fi
    mkdir -p "$(dirname "$out/$file")"
    echo "$(date -u +%FT%TZ) $file" >> "$out/log.txt"
    "$@" >> "$out/log.txt" 2>&1
    n=$?
    # First the rows, then the mark, so a mark never stands beside half a file.
    sync
    echo $n > "$out/mark" && sync "$out/mark" && mv "$out/mark" "$out/done/$name" || exit 1
    sync
}
file() { echo "$1$(echo "$2" | tr ':@' '__').jsonl"; }
duel() { # duel <folder> <seconds> <nginx> <cells>
    local folder=$1 seconds=$2 nginx=$3 cell f
    shift 3
    for cell in "$@"; do
        f=$(file "$folder/" "$cell")
        step "$f" python3 duel.py "$out/$f" "$full" "$seconds" "$hyper,$own,$nginx" "$cell"
    done
}
# rate <part> <rounds> <servers> <servers for uploads> <servers for the two loads>
rate() {
    local part=$1 rounds=$2 servers cell f
    for cell in h2:1:1000:1:4000 h2:100:8:8:1000 h1:1:16:1:5000 h1:100:16:1:1000 h2:1up100:8:8:1500; do
        f=$(file "rate/${part}_" "$cell")
        case $cell in *up*) servers=$4 ;; *) servers=$3 ;; esac
        step "$f" python3 extra.py rate "$out/$f" "$rounds" 5 "$servers" "$cell"
    done
    f=mix/$part.jsonl
    step "$f" python3 extra.py mix "$out/$f" "$rounds" 5 "$5" h2:1:8:8:1000 h2:1up1000:4:2:200
}
check() { python3 check.py 25 "$hyper,$own" h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > "$out/check.txt" 2>&1; }

if [ "$mode" = small ]; then
    # The limit that Linux chose, kept in a file: after a stop it must not be the changed one.
    if [ ! -e "$out/tcp_mem" ]; then
        cat /proc/sys/net/ipv4/tcp_mem > "$out/tcp_mem.new" && sync "$out/tcp_mem.new" \
            && mv "$out/tcp_mem.new" "$out/tcp_mem" || exit 1
    fi
    read -r low pressure most rest < "$out/tcp_mem"
    number='^[1-9][0-9]*$'
    if ! [[ $low =~ $number && $pressure =~ $number && $most =~ $number && -z $rest ]] || ((low >= pressure || pressure >= most)); then
        echo "$out/tcp_mem is not three numbers in order"
        exit 1
    fi
    usual="$low $pressure $most" twice="$((2 * low)) $((2 * pressure)) $((2 * most))"
    read -r low pressure most < /proc/sys/net/ipv4/tcp_mem
    case "$low $pressure $most" in
        "$usual" | "$twice") ;;
        *) echo "tcp_mem is $low $pressure $most now, and the run began with $usual"; exit 1 ;;
    esac
    trap 'sysctl -qw net.ipv4.tcp_mem="$usual"' EXIT
    small() { # small <folder> <rounds> <cells>
        local folder=$1 rounds=$2 cell f
        shift 2
        for cell in "$@"; do
            f=$(file "$folder/" "$cell")
            step "$f" python3 extra.py small "$out/$f" "$rounds" 20 "$hyper,$own,nginx" "$cell"
        done
    }
    sysctl -qw net.ipv4.tcp_mem="$twice" || exit 1
    small small 20 h2:1:1000:1 h2:100:1000:1 h2:100:100:10 h1:100:1000:1
    small small 40 h2:1:1000:1:1000
    sysctl -qw net.ipv4.tcp_mem="$usual" || exit 1
    small usual 12 h2:100:1000:1 h2:100:100:10 h1:100:1000:1
    date
    exit
fi

step check.txt check
duel full 3 nginx h2:1:1000:1 h2:1:8:8 h2:1:8:50 h2:100:8:8 h2:100:1000:1
duel full 3 nginx-memory h2:1up100:8:8 h2:1up100:1000:1 h2:1chunk100:8:8
duel full 3 nginx h1:1:1000:1 h1:1:16:1 h1:100:16:1 h1:100:1000:1
duel full 3 nginx-memory h1:1up100:16:1 h1:1chunk100:16:1
rate 1 "$full" "$hyper,$own,nginx" "$hyper,$own,nginx-memory" "$hyper,$own,nginx-stream"
for words in "$line h2:100:8:4@40:100" "$line h2:1up100:8:4@40:100" "$full h2:1up100:64:8@20:10000"; do
    cell=${words#* }
    f=$(file line/ "$cell")
    step "$f" python3 run.py "$out/$f" "${words% *}" 5 15 "$hyper,$own,nginx-stream" "$cell"
done
for round in $(seq "$reloads"); do
    if [ $((round % 2)) = 1 ]; then order=$hyper,$own,nginx; else order=nginx,$own,$hyper; fi
    step "reload/$round.jsonl" python3 extra.py reloads "$out/reload/$round.jsonl" "$order" h1:1:100:1:2000,h2:1:10:10:2000
done
# One step for each case and round, so a stop costs minutes. The rounds spread over the hours.
for round in $(seq "$passes"); do
    if [ $((round % 2)) = 1 ]; then order=$hyper,$own,nginx; else order=$own,$hyper; fi
    for words in full:h2:1:1000:1 full:h2:100:1000:1 full:h2:1up100:1000:1 full:h1:1:1000:1 full:h1:100:1000:1 \
        slow:h2:200 slow:h1:200 idle:h2:1000 idle:h1:1000 sites:400; do
        f=$(file "memory/${round}_" "$words")
        step "$f" python3 extra.py memory "$out/$f" "$order" "$words"
    done
done
# The rest of the rounds at a fixed rate, hours after the first ones and without nginx.
rate 2 "$more" "$hyper,$own" "$hyper,$own" "$hyper,$own"
systemctl stop 'pitu-bench-*' 2> /dev/null
date
