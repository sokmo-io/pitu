#!/bin/bash
# who.sh <server> <cell>: who asks the allocator for pieces above 12 KiB, for three seconds
cd /root/pitu71
python3 -c "import run; run.prepare(); run.start('$1')"
IFS=: read p s c m r <<< "$2"
taskset -c 1 ./https-load load to=127.0.0.1:8443 group=/sys/fs/cgroup/system.slice/pitu-bench-web.service proto=$p size=$s c=$c m=$m rate=${r:-0} warm=1 for=8 > /dev/null &
sleep 2
P=$(pgrep -f "^/root/pitu71/pitu-.*--serve" | head -1)
B=/root/pitu71/${1%@*}
nm $B | grep -E ' _rjem_(malloc|mallocx|realloc|rallocx|calloc|sdallocx)$' > /dev/null || echo "no symbols"
bpftrace -p $P -e "
uprobe:$B:_rjem_malloc /arg0 > 12288/ { @size[\"malloc\", arg0 / 4096 * 4] = count(); @who[ustack(7), arg0 / 4096 * 4] = count(); }
uprobe:$B:_rjem_mallocx /arg0 > 12288/ { @size[\"mallocx\", arg0 / 4096 * 4] = count(); @who[ustack(7), arg0 / 4096 * 4] = count(); }
uprobe:$B:_rjem_calloc /arg0 * arg1 > 12288/ { @size[\"calloc\", arg0 * arg1 / 4096 * 4] = count(); @who[ustack(7), arg0 * arg1 / 4096 * 4] = count(); }
uprobe:$B:_rjem_realloc /arg1 > 12288/ { @size[\"realloc\", arg1 / 4096 * 4] = count(); @who[ustack(7), arg1 / 4096 * 4] = count(); }
uprobe:$B:_rjem_rallocx /arg1 > 12288/ { @size[\"rallocx\", arg1 / 4096 * 4] = count(); @who[ustack(7), arg1 / 4096 * 4] = count(); }
interval:s:3 { exit(); }" 2>&1 | c++filt | sed -E 's/<([^<>]{60})[^<>]*>/<\1…>/g' | cut -c1-190 | tail -${3:-90}
wait
python3 -c "import run; run.stop()"
