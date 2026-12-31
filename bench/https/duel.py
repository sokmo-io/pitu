"""Compare servers that differ a little: duel.py <out.jsonl> <rounds> <time s> <servers> <cells>

All of them wait on processor 0, each on a port of its own, and one at a time gets
load for a moment. Runs that are seconds apart see the same machine, so the ratio
to the first server shows a difference of 2%, which separate runs hide. The order
turns around in each round (A B B A), so no server always comes first. A server
starts again before each of its runs, so memory that one run leaves behind does not
count in the next, and the rounds are separate samples for memory too.

Show the results of a file again: duel.py <out.jsonl>
"""
import json, random, statistics, sys, time
from collections import defaultdict

from failures import failures
from run import VISITORS, behind, command, disturbed, draw, group, load, opens, prepare, sh, stop, unit

PORT = 8443
KEYS = ("rps", "core_us", "p50", "p99", "mem")


def name(index):
    return f"pitu-bench-duel{index}"


def interval(values):
    """The median, and where the median of 95% of random samples lies."""
    chance = random.Random(1)
    medians = sorted(statistics.median(chance.choices(values, k=len(values))) for _ in range(2000))
    return "%.1f%% (%.1f–%.1f)" % (statistics.median(values), medians[50], medians[1949])


def start(index, server, line):
    sh(f"systemctl stop {name(index)}; systemctl reset-failed {name(index)}")
    unit(name(index), 0, command(server, PORT + index), behind(line))
    opens(PORT + index, VISITORS if line else None)


def compare(cell, rounds, seconds, servers, file):
    line = cell.partition("@")[2]
    if line:
        draw(line)
    # All of them run from the start, because they share the memory of a program.
    for index, server in enumerate(servers):
        start(index, server, line)
    # Many connections need longer until all handshakes are over, and longer still with an upload each.
    warm = 5 if int(cell.split(":")[2]) > 100 else 0.6
    for r in range(rounds):
        order = list(enumerate(servers))
        for index, server in order if r % 2 == 0 else order[::-1]:
            # A run that the host disturbed is repeated, and stays with a mark.
            for _ in range(5):
                start(index, server, line)
                time.sleep(0.3)
                row = {"server": server, "cell": cell, "round": r + 1, **load(cell, warm, seconds, PORT + index, name(index))}
                row["disturbed"] = disturbed(row)
                file.write(json.dumps(row) + "\n")
                file.flush()
                if not row["disturbed"]:
                    break
    for index, _ in enumerate(servers):
        sh(f"systemctl stop {name(index)}")
    if line:
        stop()


def show(rows, only=None):
    """The middle of each server, and its ratio to the first one in the same round."""
    cells = defaultdict(lambda: defaultdict(dict))
    repeated = defaultdict(int)
    for row in rows:
        if row["disturbed"]:
            repeated[row["cell"]] += 1
        else:
            cells[row["cell"]][row["server"]][row["round"]] = row
    for cell, servers in cells.items():
        if only and cell != only:
            continue
        base = next(iter(servers.values()))
        for server, runs in servers.items():
            middle = lambda key: statistics.median(row[key] for row in runs.values())
            line = (f"{cell:18} {server:22} {middle('rps'):6.0f}/s {middle('core_us'):6.1f} us  p50 {middle('p50') / 1000:.2f} p99 {middle('p99') / 1000:.2f} ms  "
                    f"{middle('mem'):6.1f} MiB  busy {middle('core_busy'):.0f}%, load {middle('load_busy'):.0f}%  {failures(runs.values())}  runs {len(runs)}")
            pairs = [(row, base[r]) for r, row in runs.items() if r in base]
            if runs is not base and pairs:
                line += "".join(f"  {key} {interval([100 * a[key] / max(b[key], 0.01) for a, b in pairs])}" for key in KEYS)
            print(line)
        print(f"{cell:18} {repeated[cell]} disturbed runs do not count", flush=True)


if __name__ == "__main__":
    if len(sys.argv) > 2:
        out, rounds, seconds, servers, cells = sys.argv[1:]
        prepare()
        stop()
        sh("systemctl stop 'pitu-bench-duel*'")  # of a run that was cut off
        for cell in cells.split(","):
            with open(out, "a") as file:
                compare(cell, int(rounds), seconds, servers.split(","), file)
            show(map(json.loads, open(out)), cell)
        print("DONE")
    else:
        show(map(json.loads, open(sys.argv[1])))
