"""Each change against the same engine without it, by the rule of the plan: judge.py, beside the .jsonl files

Written during the first run, before any of its numbers was read. The new pairs came before the second.
"""
import json, os, random, statistics
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
PAIRS = [("A and B, hyper for visitors", "pitu-w1ab", "pitu-w1base"),
         ("A, own engine", "pitu-w1a:pitu-http", "pitu-w1base:pitu-http"),
         ("new A and B, hyper for visitors", "pitu-w2ab", "pitu-w1base"),
         ("new A, own engine", "pitu-w2a:pitu-http", "pitu-w1base:pitu-http"),
         ("B, own engine", "pitu-w1b:pitu-http", "pitu-w1base:pitu-http"),
         ("A and B, own engine", "pitu-w1ab:pitu-http", "pitu-w1base:pitu-http"),
         ("new A and B, own engine", "pitu-w2ab:pitu-http", "pitu-w1base:pitu-http"),
         ("today to the deciding run, own", "pitu-w6ab:pitu-http", "pitu-w2ab:pitu-http"),
         ("final to before, hyper", "pitu-w6ab", "pitu-w1base"),
         ("final to before, own engine", "pitu-w6ab:pitu-http", "pitu-w1base:pitu-http"),
         ("before to nginx-memory, hyper", "pitu-w1base", "nginx-memory"),
         ("final to nginx-memory, hyper", "pitu-w6ab", "nginx-memory"),
         ("final to nginx-memory, own engine", "pitu-w6ab:pitu-http", "nginx-memory"),
         ("both to nginx-memory, hyper", "pitu-w2ab", "nginx-memory"),
         ("before to nginx-memory, own engine", "pitu-w1base:pitu-http", "nginx-memory"),
         ("both to nginx-memory, own engine", "pitu-w2ab:pitu-http", "nginx-memory")]


def interval(values):
    """The median, and where the median of 95% of random samples lies."""
    chance = random.Random(1)
    medians = sorted(statistics.median(chance.choices(values, k=len(values))) for _ in range(2000))
    return statistics.median(values), medians[50], medians[1949]


for name in ("first", "answers", "hyper", "own", "control", "final-own", "final-hyper"):
    if not os.path.exists(f"{HERE}/{name}.jsonl"):
        continue
    cells, repeated, failed = defaultdict(lambda: defaultdict(dict)), 0, 0
    for line in open(f"{HERE}/{name}.jsonl"):
        row = json.loads(line)
        failed += row["failed"]
        if row["disturbed"]:
            repeated += 1
        else:
            cells[row["cell"]][row["server"]][row["round"]] = row
    for cell, servers in cells.items():
        print(cell)
        for what, new, old in PAIRS:
            if new not in servers or old not in servers:
                continue
            both = servers[new].keys() & servers[old].keys()
            shown = []
            for key in ("rps", "core_us", "p99", "mem"):
                middle, low, high = interval([100 * servers[new][r][key] / servers[old][r][key] for r in sorted(both)])
                shown.append(f"{key} {'*' if low > 100 or high < 100 else ' '}{middle:6.1f} ({low:.1f}–{high:.1f})")
            print(f"  {what:36}" + "  ".join(shown) + f"  rounds {len(both)}")
    print(f"{name}: {repeated} runs do not count, {failed} requests failed. * is a range without 100")
