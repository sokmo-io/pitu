"""Where the memory of a server is: where.py <out.jsonl> <rounds> <time s> <servers> <cells>

Each round starts each server again, alone, so no page is shared with another
program. During the load the parts of its memory are read five times a second.
"""
import json, re, statistics, subprocess, sys, time
from collections import defaultdict

import run
from run import HERE, WEB, group

HEAD = re.compile(r"^[0-9a-f]+-[0-9a-f]+ (\S+) \S+ \S+ \S+\s*(.*)$")


def parts():
    now = defaultdict(float)
    for process in open(f"{group(WEB)}/cgroup.procs").read().split():
        kind = None
        for line in open(f"/proc/{process}/smaps"):
            head = HEAD.match(line)
            if head:
                mode, path = head[1], head[2]
                if path.startswith("[stack"):
                    kind = "stack"
                elif path.startswith("/root"):
                    kind = "program " + ("code" if "x" in mode else "written" if "w" in mode else "constants")
                elif path.startswith("/"):
                    kind = "libraries"
                elif path.startswith("["):
                    kind = "stack" if "heap" not in path else "heap"
                else:
                    kind = "heap"
            else:
                key, value = line.split(":", 1)
                if key == "Pss":
                    now[kind] += int(value.split()[0])
                    now["all"] += int(value.split()[0])
        now["threads"] = int(re.search(r"Threads:\s+(\d+)", open(f"/proc/{process}/status").read())[1])
    return dict(now)


def once(server, cell, seconds):
    run.start(server)
    before = parts()
    proto, size, connections, streams, *rate = cell.split(":")
    client = subprocess.Popen(
        f"ulimit -n 65536; exec taskset -c 1 {HERE}/https-load load to=127.0.0.1:8443 group={group(WEB)} proto={proto} "
        f"size={size} c={connections} m={streams} rate={rate[0] if rate else 0} warm=1 for={seconds}",
        shell=True, stdout=subprocess.PIPE, text=True)
    time.sleep(1.5)
    seen = []
    while client.poll() is None:
        time.sleep(0.2)
        seen.append(parts())
    load = json.loads(client.stdout.read())
    seen = seen[:-2]
    keys = sorted({key for one in seen for key in one})
    during = {key: statistics.median(one.get(key, 0) for one in seen) for key in keys}
    peak = {key: max(one.get(key, 0) for one in seen) for key in keys}
    return {"before": before, "during": during, "peak": peak, "load": load, "disturbed": run.disturbed(load)}


def show(rows):
    kinds = defaultdict(list)
    for row in rows:
        if not row["disturbed"]:
            kinds[row["cell"], row["server"]].append(row)
    for (cell, server), runs in kinds.items():
        print(f"{cell:16} {server:20} runs {len(runs)}  {statistics.median(r['load']['rps'] for r in runs):.0f}/s")
        for key in sorted({key for r in runs for key in r["during"]}):
            show = lambda name: [r[name].get(key, 0) for r in runs]
            print(f"    {key:18} before {statistics.median(show('before')):7.0f}  during {statistics.median(show('during')):7.0f} "
                  f"({min(show('during')):.0f}-{max(show('during')):.0f})  peak {statistics.median(show('peak')):7.0f} KiB")


if __name__ == "__main__":
    if len(sys.argv) > 2:
        out, rounds, seconds, servers, cells = sys.argv[1:]
        servers = servers.split(",")
        run.prepare()
        with open(out, "a") as file:
            for r in range(int(rounds)):
                for cell in cells.split(","):
                    for server in servers if r % 2 == 0 else servers[::-1]:
                        for _ in range(4):
                            row = {"server": server, "cell": cell, "round": r + 1, **once(server, cell, seconds)}
                            file.write(json.dumps(row) + "\n")
                            file.flush()
                            if not row["disturbed"]:
                                break
        run.stop()
    show([json.loads(line) for line in open(sys.argv[1])])
