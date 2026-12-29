"""Medians, and each server against the first in the same round: report.py <run.py results> [base server]

The machine is faster in some minutes than in others. Neighbouring runs share
that, so their ratio is steadier than the numbers.
"""
import json, statistics, sys
from collections import defaultdict

from failures import failures

rows, repeated, before, last = defaultdict(dict), 0, 0, 0
for line in open(sys.argv[1]):
    row = json.loads(line)
    # run.py appends to its file and counts from 1 again. Those are other rounds, not better ones.
    if row["round"] < last:
        before += last
    last = row["round"]
    if row["disturbed"]:
        repeated += 1
    else:
        rows[row["cell"], row["server"]][before + row["round"]] = row
base = sys.argv[2] if len(sys.argv) > 2 else next(iter(rows))[1]
total = defaultdict(lambda: defaultdict(list))
for (cell, server), runs in sorted(rows.items(), key=lambda item: (list(dict.fromkeys(c for c, _ in rows)).index(item[0][0]), item[0][1] != base, item[0][1])):
    middle = lambda key: statistics.median(run[key] for run in runs.values())
    speeds = [run["rps"] for run in runs.values()]
    line = (f"{cell:14} {server:16} {middle('rps'):6.0f}/s ({min(speeds)}–{max(speeds)})  {middle('core_us'):6.1f} us  p50 {middle('p50') / 1000:7.2f}  "
            f"p99 {middle('p99') / 1000:7.2f}  p99.9 {middle('p999') / 1000:7.2f} ms  {middle('mem'):6.1f} MiB  {failures(runs.values())}  runs {len(runs)}")
    if server != base:
        for key in ("rps", "core_us", "mem"):
            ratios = [100 * run[key] / rows[cell, base][r][key] for r, run in runs.items() if r in rows[cell, base]]
            if ratios:
                total[server][key].append(statistics.median(ratios))
                line += f"  {key} {statistics.median(ratios):.0f}% ({min(ratios):.0f}–{max(ratios):.0f})"
    print(line)
for server, keys in total.items():
    print(f"{'all cells':14} {server:16} " + "  ".join(f"{key} {statistics.geometric_mean(values):.0f}%" for key, values in keys.items()))
print(f"{repeated} runs were repeated because the host was busy")
