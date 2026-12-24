#!/bin/bash
# heap.sh <server>, beside the scripts of bench/https: pieces above 4 KiB that are held with 200 slow clients, by who asked
HERE=$(cd "$(dirname "$0")" && pwd); cd "$HERE" || exit 1
python3 -c "import run; run.prepare(); run.start('$1')"
B=$HERE/${1%%:*}
P=$(cat /sys/fs/cgroup/system.slice/pitu-bench-web.service/cgroup.procs | head -1)
bpftrace -p $P -e "
uprobe:$B:_rjem_malloc /arg0 > 4096/ { @w[tid] = arg0; }
uretprobe:$B:_rjem_malloc /@w[tid]/ { @s[retval] = @w[tid]; @k[retval] = ustack(7); @by[@k[retval], @w[tid] / 1024] += 1; delete(@w[tid]); }
uprobe:$B:_rjem_realloc /@s[arg0]/ { @by[@k[arg0], @s[arg0] / 1024] -= 1; delete(@s[arg0]); delete(@k[arg0]); }
uprobe:$B:_rjem_realloc /arg1 > 4096/ { @w2[tid] = arg1; }
uretprobe:$B:_rjem_realloc /@w2[tid]/ { @s[retval] = @w2[tid]; @k[retval] = ustack(7); @by[@k[retval], @w2[tid] / 1024] += 1; delete(@w2[tid]); }
uprobe:$B:_rjem_sdallocx /@s[arg0]/ { @by[@k[arg0], @s[arg0] / 1024] -= 1; delete(@s[arg0]); delete(@k[arg0]); }
interval:s:16 { clear(@s); clear(@k); clear(@w); clear(@w2); exit(); }" > "$HERE/heap-raw.txt" 2>&1 &
sleep 6
( ulimit -n 65536; timeout 14 taskset -c 1 ./https-load hold proto=h1 n=200 slow=1 size=1024 ) &
sleep 9; python3 -c "import memory; print(memory.memory())"
wait
python3 -c "import run; run.stop()"
