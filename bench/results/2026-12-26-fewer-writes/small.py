"""small.py <servers> <cells>: the exact sizes of the small writes to the visitor

Over TLS 1.3 a record is 22 bytes longer than what is in it. One WINDOW_UPDATE has 13 bytes, so it is a write of 35,
and n of them together 22 + 13 n. The answer of the application has more than 1,000.
"""
import collections, re, sys

import run, where


def look(server, cell):
    run.start(server)
    load, _ = where.loaded(cell, 7, f"perf record -q -e syscalls:sys_exit_sendto -p PROCESSES -o {where.DATA} -- sleep 3")
    text = run.sh(f"perf script -i {where.DATA} -F event,trace 2>/dev/null").stdout
    sizes = collections.Counter(int(value, 16) for value in re.findall(r"sys_exit_sendto:.*?(0x[0-9a-f]+)\s*$", text, re.M))
    print(f"== {server} {cell}: {load['rps']}/s, failed {load['failed']}, steal {load['core_steal']}%")
    windows = {size: count for size, count in sizes.items() if size < 1000 and (size - 22) % 13 == 0}
    others = {size: count for size, count in sizes.items() if size < 1000 and (size - 22) % 13}
    for name, some in (("whole WINDOW_UPDATE frames", windows), ("other below 1,000", others)):
        total = sum(some.values()) / 3 / load["rps"]
        frames = sum((size - 22) // 13 * count for size, count in some.items()) / 3 / load["rps"]
        most = ", ".join(f"{size}: {count / 3 / load['rps']:.2f}" for size, count in sorted(some.items(), key=lambda one: -one[1])[:6])
        print(f"  {name}: {total:.2f} writes for each upload" + (f" with {frames:.2f} frames" if some is windows else "") + f" ({most})")
    large = sum(count for size, count in sizes.items() if 1000 <= size < 1 << 40)
    print(f"  1,000 and more: {large / 3 / load['rps']:.2f}", flush=True)


if __name__ == "__main__":
    run.prepare()
    for cell in sys.argv[2].split(","):
        for server in sys.argv[1].split(","):
            look(server, cell)
    run.stop()
    print("DONE")
