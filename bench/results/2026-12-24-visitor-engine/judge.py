"""The limits of RFC 0003 for each case: judge.py, beside duel.jsonl and memory.jsonl

The first server of a case is hyper. The plan gives the original rules.
RFC 0003 added the p99 margin after the run.
"""
import json, os, random, statistics
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))


def rows(name):
    return [json.loads(line) for line in open(f"{HERE}/{name}")]


def interval(values):
    """The same as in duel.py."""
    chance = random.Random(1)
    medians = sorted(statistics.median(chance.choices(values, k=len(values))) for _ in range(2000))
    return statistics.median(values), medians[50], medians[1949]


def word(name, middle, low, high):
    if name == "requests":
        return "Missed" if middle < 97 else "Met" if low >= 97 else "Not decidable"
    # Both memory and p99 allow an increase of at most 5%.
    return "Missed" if middle > 105 else "Met" if high <= 105 else "Not decidable"


def show(case, name, own, base):
    middle, low, high = interval([100 * a / b for a, b in zip(own, base)])
    print(f"{case:20} {name:9} {statistics.median(base):9.1f} {statistics.median(own):9.1f}  "
          f"{middle:6.1f}% ({low:.1f}–{high:.1f})  {word(name, middle, low, high)}")


cells = defaultdict(lambda: defaultdict(dict))
for row in rows("duel.jsonl"):
    if not row["disturbed"]:
        cells[row["cell"]][row["server"].partition(":")[2]][row["round"]] = row
for cell, servers in cells.items():
    pairs = [(servers["pitu-http"][r], servers["hyper"][r]) for r in sorted(servers["hyper"]) if r in servers["pitu-http"]]
    # At a fixed rate both answer the same number.
    keys = {"p99": "p99", "memory": "mem"} if cell.count(":") == 4 else {"requests": "rps", "p99": "p99", "memory": "mem"}
    for name, key in keys.items():
        show(cell, name, [a[key] for a, _ in pairs], [b[key] for _, b in pairs])
    print(f"{'':20} pairs {len(pairs)}, failed {sum(row['failed'] for pair in pairs for row in pair)}")
waits = defaultdict(lambda: defaultdict(list))
for row in rows("memory.jsonl"):
    waits[row["case"]][row["server"].partition(":")[2]].append(row["during"]["pss"])
for case, servers in waits.items():
    show(case, "memory", servers["pitu-http"], servers["hyper"])
    print(f"{'':20} rounds {len(servers['hyper'])}, nginx {statistics.median(servers['']):.1f} MiB in {len(servers[''])}")
