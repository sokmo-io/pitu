"""Compare servers that differ a little: duel.py <out.jsonl> <rounds> <time s> <servers> <cells>

All of them wait on processor 0, each on a port of its own, and one at a time gets
load for a moment. Runs that are seconds apart see the same machine, so the ratio
to the first server shows a difference of 2%, which separate runs hide.
"""
import json, random, statistics, sys

from run import command, disturbed, group, load, opens, prepare, sh, stop, unit

PORT = 8443


def name(index):
    return f"pitu-bench-duel{index}"


def interval(values):
    """The median, and where the median of 95% of random samples lies."""
    medians = sorted(statistics.median(random.choices(values, k=len(values))) for _ in range(2000))
    return "%.1f%% (%.1f–%.1f)" % (statistics.median(values), medians[50], medians[1949])


def compare(cell, rounds, seconds, servers, file):
    for index, server in enumerate(servers):
        unit(name(index), 0, command(server, PORT + index))
        opens(PORT + index)
    rows = [[] for _ in servers]
    # Many connections need longer until all handshakes are over.
    warm = 2 if int(cell.split(":")[2]) > 100 else 0.6
    for r in range(rounds):
        # Another server closes its connections just before, so its place is random.
        for index in random.sample(range(len(servers)), len(servers)):
            for _ in range(5):
                row = load(cell, warm, seconds, PORT + index, name(index))
                if not disturbed(row):
                    break
            rows[index].append(row)
            row_out = {"server": servers[index], "cell": cell, "round": r + 1, "disturbed": disturbed(row), **row}
            file.write(json.dumps(row_out) + "\n")
            file.flush()
    for index, server in enumerate(servers):
        middle = lambda key: statistics.median(row[key] for row in rows[index])
        ratios = "  ".join(f"{key} {interval([100 * a[key] / b[key] for a, b in zip(rows[index], rows[0])])}" for key in ("rps", "core_us", "user_us"))
        print(f"{cell:12} {server:24} {middle('rps'):6.0f}/s {middle('core_us'):6.1f} us  p50 {middle('p50') / 1000:.2f} p99 {middle('p99') / 1000:.2f} ms  "
              f"{rows[index][-1]['mem']:6.1f} MiB  {ratios}  failed {sum(row['failed'] for row in rows[index])}", flush=True)
        sh(f"systemctl stop {name(index)}")
    file.flush()


if __name__ == "__main__":
    out, rounds, seconds, servers, cells = sys.argv[1:]
    prepare()
    stop()
    sh("systemctl stop 'pitu-bench-duel*'")  # of a run that was cut off
    with open(out, "a") as file:
        for cell in cells.split(","):
            compare(cell, int(rounds), seconds, servers.split(","), file)
    print("DONE")
