"""Prints tables.md from the raw rows beside this script: tables.py > tables.md"""
import json, statistics, sys
from pathlib import Path

HERE = Path(__file__).parent
SYSTEMS = "26.04", "24.04"
FILES = "data.json", "page.html", "app.css"
NAMES = {
    "nginx": "nginx",
    "nginx-prepared": "nginx, prepared files",
    "pitu-old": "Pitu before",
    "pitu-copies": "Pitu",
}


def rows(system, name):
    found = {}
    for line in (HERE / f"ubuntu-{system}" / name).read_text().splitlines():
        row = json.loads(line)
        found.setdefault((row["server"], row["file"], row["coding"]), {})[row["round"]] = row
    return found


def middle(values, digits=0):
    values = sorted(values)
    return f"{statistics.median(values):,.{digits}f} ({values[0]:,.{digits}f} to {values[-1]:,.{digits}f})"


def verdict(ratios):
    """A difference counts only when every round agrees."""
    return "less in every round" if max(ratios) < 100 else "more in every round" if min(ratios) > 100 else "no clear difference"


def compare(found, ours, theirs, value):
    mine, other = found[ours], found[theirs]
    assert mine.keys() == other.keys()
    ratios = [value(mine[i]) / value(other[i]) * 100 for i in sorted(mine)]
    return f"{middle(ratios)} | {verdict(ratios)}"


def cpu(row):
    return row["cpu_us"]


def peak(row):
    return row["peak"]["pss"]


def against(found, title, value, unit, digits, cases):
    print(f"\n### {title}\n\n| File | Pitu | Compared with | Pitu, {unit} | The other, {unit} | Pitu in % of it | Pitu needs |")
    print("| --- | --- | --- | ---: | ---: | ---: | --- |")
    for file in FILES:
        for coding, other, its in cases:
            keys = ("pitu-copies", file, coding), (other, file, its)
            figures = " | ".join(middle(map(value, found[key].values()), digits) for key in keys)
            print(f"| `{file}` | {coding} | {NAMES[other]}, {its} | {figures} | {compare(found, *keys, value)} |")


def main():
    for system in SYSTEMS:
        found = rows(system, "speed.jsonl")
        print(f"\n## Ubuntu {system}")
        gzip = [("gzip", other, "gzip") for other in ("nginx", "nginx-prepared", "pitu-old")]
        plain = [("none", other, "none") for other in ("nginx", "pitu-old")]
        against(found, "Processor time of one answer", cpu, "µs", 0, gzip + [("zstd", "pitu-old", "zstd")] + plain)
        against(found, "Memory at the peak, 16 connections", peak, "MiB", 1, gzip)
        print("\n### Size of an answer in bytes\n\n| File | Original | " + " | ".join(f"{name}, gzip" for name in NAMES.values()) + " | Pitu, zstd |")
        print("| --- |" + " ---: |" * 6)
        for file in FILES:
            keys = [(server, file, "gzip") for server in NAMES] + [("pitu-copies", file, "zstd")]
            sizes = [max(row["bytes"][1] for row in found[key].values() if not row["plain"]) for key in keys]
            print(f"| `{file}` | {found['nginx', file, 'gzip'][0]['original']:,} | " + " | ".join(f"{size:,}" for size in sizes) + " |")
        left = {key: sum(row["plain"] for row in runs.values()) for key, runs in found.items() if key[2] != "none"}
        print("\nAnswers that left without compression: " + (", ".join(f"{count:,} for {NAMES[key[0]]} ({key[1]}, {key[2]})" for key, count in left.items() if count) or "none") + ".")
        print("\n### 256 connections that ask for `app.css` four times\n\n| Server | Coding | Before, MiB | Peak, MiB | 15 s later, MiB | Processor time, µs | Answers without compression |")
        print("| --- | --- | ---: | ---: | ---: | ---: | ---: |")
        for (server, _, coding), runs in rows(system, "wave.jsonl").items():
            runs = runs.values()
            parts = [middle((row[part]["pss"] for row in runs), 1) for part in ("before", "peak", "after")]
            share = "—" if coding == "none" else middle(row["plain"] / row["requests"] * 100 for row in runs) + " %"
            print(f"| {NAMES[server]} | {coding} | {' | '.join(parts)} | {middle(map(cpu, runs))} | {share} |")


if __name__ == "__main__":
    sys.exit(main())
