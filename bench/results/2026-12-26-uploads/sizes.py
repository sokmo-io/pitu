"""How much each write of a server hands over: sizes.py <servers> <cells>, beside where.py and the scripts of bench/https"""
import collections, re, sys

import run, where

EDGES = (0, 64, 256, 2048, 20_000, 40_000, 70_000, 1 << 40)


def look(server, cell):
    run.start(server)
    events = " ".join(f"-e syscalls:sys_exit_{name}" for name in ("sendto", "write", "writev"))
    load, _ = where.loaded(cell, 7, f"perf record -q {events} -p PROCESSES -o {where.DATA} -- sleep 3")
    text = run.sh(f"perf script -i {where.DATA} -F event,trace 2>/dev/null").stdout
    sizes = collections.defaultdict(collections.Counter)
    for name, value in re.findall(r"sys_exit_(\w+):.*?(0x[0-9a-f]+)\s*$", text, re.M):
        size = int(value, 16)
        # An error is a negative number: nothing left.
        size = 0 if size >> 63 else size
        sizes[name][next(edge for edge in EDGES if size <= edge)] += 1
    print(f"== {server} {cell}: {load['rps']}/s, failed {load['failed']}, steal {load['core_steal']}%")
    for name, counts in sizes.items():
        parts = [f"up to {edge if edge < 1 << 40 else 'more'}: {counts[edge] / 3 / load['rps']:.2f}" for edge in EDGES if counts[edge]]
        print(f"  {name} for each upload, by bytes: " + ", ".join(parts), flush=True)


if __name__ == "__main__":
    run.prepare()
    for cell in sys.argv[2].split(","):
        for server in sys.argv[1].split(","):
            look(server, cell)
    run.stop()
    print("DONE")
