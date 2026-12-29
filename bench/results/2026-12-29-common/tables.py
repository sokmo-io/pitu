"""The tables of the document from the raw files beside this script: tables.py [folder]
With --json it prints the same figures for the website: every figure as the middle, the lowest and the highest round.

A run that the host disturbed does not count. A percentage compares two servers in the same round.
Bold is a server that is better than every other one in every round that counts. For memory, whose rounds are not
neighbours, its range must not touch another one. Where nothing is bold, the rounds do not agree.
A question mark is a server without a run that counts. Then nothing in the row is bold. Reloads are judged like memory,
and only when each server has two runs that count.
"""
import json, statistics, sys
from collections import defaultdict
from pathlib import Path

ARGUMENTS = [a for a in sys.argv[1:] if a != "--json"]
FOLDER = Path(ARGUMENTS[0]) if ARGUMENTS else Path(__file__).parent
SERVERS = {"nginx": "nginx", "pitu-main": "Pitu", "apache": "Apache", "caddy": "Caddy"}
UPLOADS = {"nginx": "nginx", "nginx-memory": "nginx, in memory", "nginx-stream": "nginx, passed on", "pitu-main": "Pitu"}
CASES = {
    "sites:1": "1 site, no connection",
    "idle:h1:1000": "1,000 quiet HTTP/1.1 connections",
    "idle:h2:1000": "1,000 quiet HTTP/2 connections",
    "full:h1:1:1000:1": "HTTP/1.1, 1 KB, 1,000, full load",
    "full:h1:100:1000:1": "HTTP/1.1, 100 KB, 1,000, full load",
    "full:h2:1:1000:1": "HTTP/2, 1 KB, 1,000 × 1, full load",
    "full:h2:100:1000:1": "HTTP/2, 100 KB, 1,000 × 1, full load",
}
PROTOCOLS = {"h1": "HTTP/1.1", "h2": "HTTP/2"}


def read(name):
    return [json.loads(line) for line in open(FOLDER / name)]


def rounds(rows):
    """The run that counts, for each cell, server and round."""
    found = defaultdict(lambda: defaultdict(dict))
    for row in rows:
        if not row.get("disturbed"):
            found[row["cell"]][row["server"]][row["round"]] = row
    return found


def short(value):
    return f"{value:,.0f}" if value >= 10 else f"{value:.1f}"


def ranged(values, text=short):
    if not values:
        return "?"
    return f"{text(statistics.median(values))} ({text(min(values))}–{text(max(values))})"


def better(a, b, key, more):
    """Whether a is better than b in every round that both have. Without one, no round of a may be worse than one of b."""
    if not a or not b:
        return False
    pairs = [(a[r][key], b[r][key]) for r in a if r in b] or [(x[key], y[key]) for x in a.values() for y in b.values()]
    return all(x > y if more else x < y for x, y in pairs)


def lead(runs, servers, key, more):
    return next((s for s in servers if all(better(runs[s], runs[o], key, more) for o in servers if o != s)), None)


def lowest(values):
    """The one whose range lies below all others."""
    if not all(values.values()):
        return None
    return next((s for s in values if all(max(values[s]) < min(values[o]) for o in values if o != s)), None)


def enough(values):
    return all(len(v) > 1 for v in values.values())


def mark(text, bold):
    """The first figure in bold."""
    first, *rest = text.split(" (", 1)
    return " (".join([f"**{first}**", *rest]) if bold else text


def ratios(runs, base, key):
    return [100 * run[key] / base[r][key] for r, run in runs.items() if r in base]


def whole(value):
    return f"{value:,.0f}"


def words(cell, uploads=False):
    protocol, size, connections, streams, *rate = cell.split(":")
    count = f"{int(connections):,}" + (f" × {streams}" if protocol == "h2" else "")
    return [PROTOCOLS[protocol], "Upload of 100 KB" if uploads else f"{size} KB", count]


def table(head, rows):
    print("| " + " | ".join(head) + " |")
    print("|" + " --- |" * len(head))
    for row in rows:
        print("| " + " | ".join(row) + " |")
    print()


def speeds(name, servers, uploads=False, pairs=("nginx",)):
    found = rounds(read(name))
    first = ["Protocol", "Answer", "Connections"]
    names = list(servers.values())
    print("Requests per second:\n")
    rows = []
    for cell, runs in found.items():
        best = lead(runs, servers, "rps", True)
        rows.append(words(cell, uploads) + [mark(ranged([r["rps"] for r in runs[s].values()], whole), s == best) for s in servers])
    table(first + names, rows)
    for base in pairs:
        others = [s for s in servers if s != base]
        for key, title in (("rps", "Requests"), ("p99", "p99")):
            print(f"{title} in percent of {servers[base]} in the same round:\n")
            table(first + [servers[s] for s in others],
                  [words(c, uploads) + [ranged(ratios(runs[s], runs[base], key), whole) for s in others] for c, runs in found.items()])
    print("p50 / p99 in milliseconds, with the range of the p99:\n")
    rows = []
    for cell, runs in found.items():
        best = lead(runs, servers, "p99", False)
        rows.append(words(cell, uploads) + [f"{short(statistics.median(r['p50'] / 1000 for r in runs[s].values()))} / {mark(ranged([r['p99'] / 1000 for r in runs[s].values()]), s == best)}" for s in servers])
    table(first + names, rows)
    print("p99.9 / average that follows from the connections and the requests, in milliseconds:\n")
    rows = []
    for cell, runs in found.items():
        connections, streams = (int(n) for n in cell.split(":")[2:4])
        rows.append(words(cell, uploads) + [f"{short(statistics.median(r['p999'] / 1000 for r in runs[s].values()))} / {short(1000 * connections * streams / statistics.median(r['rps'] for r in runs[s].values()))}" for s in servers])
    table(first + names, rows)
    print("Memory in MiB during these runs:\n")
    rows = []
    for cell, runs in found.items():
        values = {s: [r["mem"] for r in runs[s].values()] for s in servers}
        rows.append(words(cell, uploads) + [mark(ranged(values[s]), s == lowest(values)) for s in servers])
    table(first + names, rows)
    print("Rounds that count: " + "; ".join(f"{c}: " + ", ".join(f"{servers[s]} {len(runs[s])}" for s in servers) for c, runs in found.items()))
    rows = read(name)
    steal, load = [r for r in rows if r["core_steal"] > 1.5], [r for r in rows if r["core_steal"] <= 1.5 and r["load_steal"] > 3]
    print(f"{len(rows)} runs, {len(steal) + len(load)} do not count: {len(steal)} web server, {len(load)} load\n")


def memory():
    found = defaultdict(lambda: defaultdict(list))
    for row in read("memory.jsonl"):
        if not row.get("disturbed") or not row["case"].startswith("full"):
            found[row["case"]][row["server"]].append(row)
    rows = []
    for case, runs in found.items():
        for when, name in (("before" if case.startswith("sites") else "during", CASES[case]), ("after", "One minute later")):
            if when == "after" and not case.startswith("full"):
                continue
            values = {s: [r[when]["pss"] for r in runs[s]] for s in SERVERS}
            rows.append([name] + [mark(ranged(values[s], lambda n: f"{n:.1f}"), s == lowest(values)) for s in SERVERS])
    table(["Case"] + list(SERVERS.values()), rows)
    print("Runs that count: " + "; ".join(f"{c}: " + ", ".join(str(len(runs[s])) for s in SERVERS) for c, runs in found.items()) + "\n")


def reloads():
    found = defaultdict(list)
    for row in read("reload.jsonl"):
        if not row.get("disturbed"):
            found[row["cell"][:2], row["reloads"], row["server"]].append(row)
    rows = []
    def add(title, protocol, reloads, key, text, scale=1, judge=True):
        values = {s: [r[key] / scale for r in found[protocol, reloads, s]] for s in SERVERS}
        best = lowest(values) if judge and enough(values) else None
        rows.append([f"{title}, {PROTOCOLS[protocol]}"] + [mark(ranged(values[s], text), s == best) for s in SERVERS])

    for key, title in (("failed", "Requests lost"), ("retried", "Requests sent again"), ("reopened", "Connections closed")):
        for protocol in PROTOCOLS:
            add(title, protocol, 10, key, whole)
    for protocol in PROTOCOLS:
        add("p99 without a reload in ms", protocol, 0, "p99", short, 1000)
        add("p99 with ten reloads in ms", protocol, 10, "p99", short, 1000)
    for protocol in PROTOCOLS:
        add("Answers of 40,000 requests", protocol, 10, "done", whole, judge=False)
    table(["Ten reloads"] + list(SERVERS.values()), rows)
    print("Runs that count: " + ", ".join(f"{p} {n} {SERVERS[s]} {len(r)}" for (p, n, s), r in found.items()))


def three(values, text=short):
    if not values:
        return None
    return [text(statistics.median(values)), text(min(values)), text(max(values))]


def cases(name, servers, base):
    """The cases of one file, with Pitu against the base in the same rounds."""
    answer = []
    for cell, runs in rounds(read(name)).items():
        protocol, size, connections, streams, *_ = cell.split(":")
        entry = {"cell": cell, "protocol": PROTOCOLS[protocol], "answer": "100 KB" if "up" in size else f"{size} KB",
                 "connections": f"{int(connections):,}", "streams": streams, "servers": {}}
        for s, title in servers.items():
            runs_of = list(runs[s].values())
            entry["servers"][title] = {
                "rounds": len(runs_of), "requests": three([r["rps"] for r in runs_of], whole),
                "p50": three([r["p50"] / 1000 for r in runs_of]), "p99": three([r["p99"] / 1000 for r in runs_of]),
            }
        for key, title, more in (("rps", "requests", True), ("p99", "p99", False)):
            best = lead(runs, servers, key, more)
            ahead = [s for s, o in (("pitu-main", base), (base, "pitu-main")) if better(runs[s], runs[o], key, more)]
            entry[title] = {"best": servers.get(best), "ahead": servers[ahead[0]] if ahead else None,
                            "ofBase": three(ratios(runs["pitu-main"], runs[base], key), whole)}
        answer.append(entry)
    return answer


def figures():
    speed = read("speed.jsonl")
    kept = defaultdict(lambda: defaultdict(list))
    for row in read("memory.jsonl"):
        if not row.get("disturbed") or not row["case"].startswith("full"):
            kept[row["case"]][row["server"]].append(row)
    memory = []
    for case, runs in kept.items():
        for when, later in (("before" if case.startswith("sites") else "during", False), ("after", True)):
            if later and not case.startswith("full"):
                continue
            values = {s: [r[when]["pss"] for r in runs[s]] for s in SERVERS}
            pair = {s: values[s] for s in ("nginx", "pitu-main")}
            memory.append({"case": case, "later": later, "best": SERVERS.get(lowest(values)), "ahead": SERVERS.get(lowest(pair)),
                           "servers": {SERVERS[s]: three(v, lambda n: f"{n:.1f}") for s, v in values.items()}})
    found = defaultdict(list)
    for row in read("reload.jsonl"):
        if not row.get("disturbed"):
            found[row["cell"][:2], row["reloads"], row["server"]].append(row)
    reload = []
    for protocol, name in PROTOCOLS.items():
        for reloads, key, scale, text in ((10, "failed", 1, whole), (10, "retried", 1, whole), (10, "reopened", 1, whole),
                                          (0, "p99", 1000, short), (10, "p99", 1000, short), (10, "done", 1, whole)):
            values = {s: [r[key] / scale for r in found[protocol, reloads, s]] for s in SERVERS}
            pair = {s: values[s] for s in ("nginx", "pitu-main")}
            judged = key != "done"
            reload.append({"protocol": name, "reloads": reloads, "measure": key, "best": SERVERS.get(lowest(values)) if judged and enough(values) else None,
                           "ahead": SERVERS.get(lowest(pair)) if judged and enough(pair) else None,
                           "servers": {SERVERS[s]: three(v, text) for s, v in values.items()}})
    return {
        "speed": cases("speed.jsonl", SERVERS, "nginx"), "steady": cases("steady.jsonl", SERVERS, "nginx"),
        "uploads": cases("uploads.jsonl", UPLOADS, "nginx-memory"), "memory": memory, "reload": reload,
        "runs": {"made": len(speed), "notCounted": sum(bool(r["disturbed"]) for r in speed)},
    }


if "--json" in sys.argv:
    print(json.dumps(figures(), indent=1, ensure_ascii=False))
    sys.exit()
for name, work in (("speed.jsonl", lambda: speeds("speed.jsonl", SERVERS)), ("steady.jsonl", lambda: speeds("steady.jsonl", SERVERS)),
                   ("uploads.jsonl", lambda: speeds("uploads.jsonl", UPLOADS, True, ("nginx-memory", "nginx"))), ("memory.jsonl", memory), ("reload.jsonl", reloads)):
    if (FOLDER / name).exists():
        print(f"## {name}\n")
        work()
