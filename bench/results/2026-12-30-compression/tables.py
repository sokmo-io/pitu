"""Prints tables.md from the raw rows beside this script: tables.py > tables.md"""
import json, statistics, sys
from pathlib import Path

HERE = Path(__file__).parent
SYSTEMS = "26.04", "24.04"
FILES = "data.json", "page.html", "app.css"


def rows(system, name):
    found = {}
    for line in (HERE / f"ubuntu-{system}" / name).read_text().splitlines():
        row = json.loads(line)
        found.setdefault((row["server"].split("-")[0], row["file"], row["coding"]), {})[row["round"]] = row
    return found


def middle(values, digits=0):
    values = sorted(values)
    return f"{statistics.median(values):,.{digits}f} ({values[0]:,.{digits}f} to {values[-1]:,.{digits}f})"


def verdict(ratios):
    """A difference counts only when every round agrees."""
    return "less in every round" if max(ratios) < 100 else "more in every round" if min(ratios) > 100 else "no clear difference"


def compare(found, pitu, nginx, value):
    mine, other = found[pitu], found[nginx]
    ratios = [value(mine[i]) / value(other[i]) * 100 for i in sorted(mine)]
    return f"{middle(ratios, 1)} | {verdict(ratios)}"


def cpu(row):
    return row["cpu_us"]


def main():
    for system in SYSTEMS:
        found = rows(system, "speed.jsonl")
        assert all(row.get("plain", 0) == 0 for runs in found.values() for row in runs.values())
        print(f"\n## Ubuntu {system}\n\n### Processor time of one answer\n\n| File | nginx | Pitu | nginx, µs | Pitu, µs | Pitu in % of nginx | Pitu needs |")
        print("| --- | --- | --- | ---: | ---: | ---: | --- |")
        for file in FILES:
            for theirs, ours in ("none", "none"), ("gzip", "gzip"), ("gzip", "zstd"):
                keys = ("pitu", file, ours), ("nginx", file, theirs)
                times = " | ".join(middle(cpu(row) for row in found[key].values()) for key in reversed(keys))
                print(f"| `{file}` | {theirs} | {ours} | {times} | {compare(found, *keys, cpu)} |")
        print("\n### Size of an answer in bytes\n\n| File | Original | nginx gzip | Pitu gzip | Pitu zstd |\n| --- | ---: | ---: | ---: | ---: |")
        for file in FILES:
            sizes = [max(row["bytes"][1] for row in found[key].values())
                     for key in (("nginx", file, "gzip"), ("pitu", file, "gzip"), ("pitu", file, "zstd"))]
            original = found["nginx", file, "gzip"][0]["original"]
            print(f"| `{file}` | {original:,} | " + " | ".join(f"{size:,}" for size in sizes) + " |")
        print("\n### Memory at the peak, 16 connections\n\n| File | Coding | nginx, MiB | Pitu, MiB | Pitu needs |\n| --- | --- | ---: | ---: | --- |")
        for file in FILES:
            for coding in "none", "gzip":
                keys = ("pitu", file, coding), ("nginx", file, coding)
                peak = lambda row: row["peak"]["pss"]
                nginx, pitu = (middle((peak(row) for row in found[key].values()), 1) for key in reversed(keys))
                print(f"| `{file}` | {coding} | {nginx} | {pitu} | {compare(found, *keys, peak).split(' | ')[1]} |")
        wave = rows(system, "wave.jsonl")
        print("\n### Memory in MiB, 256 connections that ask for `app.css` four times\n\n| Server | Coding | Before | Peak | 15 s later | Answers without compression |\n| --- | --- | ---: | ---: | ---: | ---: |")
        for (server, _, coding), runs in wave.items():
            runs = runs.values()
            parts = [middle((row[part]["pss"] for row in runs), 1) for part in ("before", "peak", "after")]
            share = middle(row["plain"] / row["requests"] * 100 for row in runs)
            print(f"| {server} | {coding} | {' | '.join(parts)} | {share} % |")


if __name__ == "__main__":
    sys.exit(main())
