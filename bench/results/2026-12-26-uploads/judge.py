"""Who is ahead in each case, from duel.jsonl: judge.py [the server that the others are compared with]

The plan has the rule: ahead or behind when the range of the ratios does not contain 100. The fair
opponent of Pitu is the faster of nginx-memory and nginx-stream.
"""
import json, os, random, statistics, sys
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
FAIR = ("nginx-memory", "nginx-stream")


def interval(values):
    """The median, and where the median of 95% of random samples lies, as in duel.py."""
    chance = random.Random(1)
    medians = sorted(statistics.median(chance.choices(values, k=len(values))) for _ in range(2000))
    return statistics.median(values), medians[50], medians[1949]


cells, disturbed, failed = defaultdict(lambda: defaultdict(dict)), 0, 0
for line in open(f"{HERE}/duel.jsonl"):
    row = json.loads(line)
    failed += row["failed"]
    if row["disturbed"]:
        disturbed += 1
    else:
        cells[row["cell"]][row["server"]][row["round"]] = row
for cell, servers in cells.items():
    base = sys.argv[1] if len(sys.argv) > 1 else next(iter(servers))
    middle = lambda server, key: statistics.median(row[key] for row in servers[server].values())
    fair = max(FAIR, key=lambda server: middle(server, "rps"))
    for server, runs in servers.items():
        line = (f"{cell:18} {server:20} {middle(server, 'rps'):6.0f}/s  p99 {middle(server, 'p99') / 1000:6.1f} ms  "
                f"{middle(server, 'core_us'):6.1f} us  {middle(server, 'mem'):5.1f} MiB  busy {middle(server, 'core_busy'):3.0f}%, load {middle(server, 'load_busy'):3.0f}%  runs {len(runs):2}")
        if server != base:
            for key in ("rps", "p99", "core_us", "mem"):
                pairs = [100 * runs[r][key] / servers[base][r][key] for r in runs if r in servers[base]]
                line += "  %s %.1f (%.1f–%.1f)" % (key, *interval(pairs))
                if key == "rps":
                    _, low, high = interval(pairs)
                    word = "ahead" if low > 100 else "behind" if high < 100 else "no clear difference"
            line += f"  {word}" + ("  THE FAIR OPPONENT" if server == fair else "")
        print(line)
print(f"{disturbed} runs do not count, {failed} requests failed")
