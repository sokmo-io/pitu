"""The limits of plan.md: judge.py <folder of results>...

One folder for each server: ubuntu-24.04, ubuntu-26.04 and small. The names matter, because a
server without results must not go unnoticed. Exit status 0 only if the default may change.
"""
import json, math, os, random, statistics, sys
from collections import defaultdict
from fractions import Fraction
from glob import glob

SERVERS = ("ubuntu-24.04", "ubuntu-26.04", "small")
# The cases that the engine was made for, one for each protocol.
MAIN = ("h2:1:1000:1", "h1:1:1000:1")
MIX = "h2:1:8:8:1000+h2:1up1000:4:2:200"
# The planned rounds of each case. full.sh has the same list.
DUELS = {
    **dict.fromkeys(("h2:1:1000:1", "h2:1:8:8", "h2:1:8:50", "h2:100:8:8", "h2:100:1000:1", "h2:1up100:8:8",
                     "h2:1up100:1000:1", "h2:1chunk100:8:8", "h1:1:1000:1", "h1:1:16:1", "h1:100:16:1",
                     "h1:100:1000:1", "h1:1up100:16:1", "h1:1chunk100:16:1", "h2:1up100:64:8@20:10000"), 40),
    # In two parts, 40 rounds with nginx and 80 without.
    **dict.fromkeys(("h2:1:1000:1:4000", "h2:100:8:8:1000", "h2:1up100:8:8:1500", "h1:1:16:1:5000", "h1:100:16:1:1000", MIX), 120),
    **dict.fromkeys(("h2:100:8:4@40:100", "h2:1up100:8:4@40:100"), 20),
}
RELOADS = dict.fromkeys(("h1:1:100:1:2000", "h2:1:10:10:2000"), 20)
MEMORY = dict.fromkeys(("full:h2:1:1000:1", "full:h2:100:1000:1", "full:h2:1up100:1000:1", "full:h1:1:1000:1",
                        "full:h1:100:1000:1", "slow:h2:200", "slow:h1:200", "idle:h2:1000", "idle:h1:1000", "sites:400"), 6)
SMALL = {**dict.fromkeys(("h2:1:1000:1", "h2:100:1000:1", "h2:100:100:10", "h1:100:1000:1"), 20), "h2:1:1000:1:1000": 40}
# The small server with the memory for TCP that Linux gives it. Shown first in the notes, decides nothing.
USUAL = dict.fromkeys(("h2:100:1000:1", "h2:100:100:10", "h1:100:1000:1"), 12)
MET, OPEN, MISSED, NOTHING = "Met", "Not decidable", "Missed", "No result"


def percent(own, base):
    """Exact, or 9.66 of 9.2 would be a little more than 105%."""
    return 100 * Fraction(str(own)) / max(Fraction(str(base)), Fraction(1, 100))


def interval(values):
    """The median and its 95% range, as RFC 0003 says: the samples are drawn from the pairs in round order."""
    chance, count = random.Random(1), len(values)
    order = sorted(range(count), key=values.__getitem__)
    ordered, place = [values[i] for i in order], [0] * count
    for number, i in enumerate(order):
        place[i] = number
    medians = []
    for _ in range(2000):
        # Places in the sorted list are quicker to sort than the values.
        places = sorted(chance.choices(place, k=count))
        medians.append((ordered[places[(count - 1) // 2]] + ordered[places[count // 2]]) / 2)
    medians.sort()
    return statistics.median(values), medians[50], medians[1949]


def word(limit, middle, low, high):
    if limit.startswith("requests"):
        return MISSED if middle < 97 else MET if low >= 97 else OPEN
    return MISSED if middle > 105 else MET if high <= 105 else OPEN


def wide(limit, low, high):
    """Not decidable, and the range reaches twice as far as the limit: too little is known."""
    return low < 94 if limit.startswith("requests") else high > 110


def gain(requests, memory):
    """The main case: 10% more requests or 20% less memory. Each is (middle, low, high)."""
    if requests[1] >= 110 or memory[2] <= 80:
        return MET
    return OPEN if requests[0] >= 110 or memory[0] <= 80 else MISSED


def losses(own, base):
    """Requests that failed, or connections that closed. RFC 0003 has no limit for them, the plan does."""
    return MET if own == 0 else MISSED if own > base else OPEN


def status(folder, name):
    """How a step of full.sh ended: 0, another number, or None while it has not."""
    try:
        with open(f"{folder}/done/{name}") as file:
            return int(file.read())
    # An empty file is a step that was cut off while it wrote its end.
    except (OSError, ValueError):
        return None


def rows(folder, kind):
    """All rows of finished steps. What a stop cut off has another name."""
    for name in sorted(glob(f"{folder}/{kind}/*.jsonl")):
        if status(folder, f"{kind}-{os.path.basename(name)}") != 0:
            continue
        with open(name) as file:
            for line in file:
                yield os.path.basename(name), json.loads(line)


def good(row):
    return not row["disturbed"] and row.get("steady", True)


def loads(row):
    """The loads of a run: one, two at the same time, or none for memory in a quiet case."""
    return [load for load in (row.get("load"), row if "rps" in row else None, row.get("heavy")) if load]


def closed(row):
    """Connections that the server closed, or that never opened. The load opens them again and loses no request."""
    # A connection that opened and ended with an error is in "reopened" already.
    never = lambda load: sum(count for text, count in load.get("connection_errors", {}).items() if text.startswith(("connect:", "handshake:")))
    return row.get("closed", 0) + sum(load.get("reopened", 0) + never(load) for load in loads(row))


def answered(case, row):
    """Whether every load of the case ran and got answers. A server that answers nobody needs little memory."""
    if case.startswith("full:"):
        needed = [row.get("load")]
    elif case.startswith(("slow:", "idle:", "sites:")):
        needed = []
    else:
        needed = [row, row.get("heavy")] if case == MIX else [row]
    return all(load and load.get("rps", 0) > 0 for load in needed + loads(row))


class Verdict:
    def __init__(self):
        self.lines, self.words = [], []

    def add(self, server, case, limit, result, text="", is_wide=False):
        self.words.append((result, is_wide))
        self.lines.append(f"{server:13} {case:36} {limit:10} {result:14} {text}{'  TOO WIDE' if is_wide else ''}")

    def ratio(self, server, case, limit, pairs):
        """One limit from pairs of (pitu-http, hyper). Gives its interval."""
        own, base = zip(*pairs)
        found = interval([percent(a, b) for a, b in pairs])
        result = word(limit, *found)
        self.add(server, case, limit, result, "%.1f%% (%.1f–%.1f), hyper %.1f, pitu-http %.1f, pairs %d" % (
            *found, statistics.median(base), statistics.median(own), len(pairs)), result == OPEN and wide(limit, *found[1:]))
        return found

    def outcome(self):
        words = [result for result, _ in self.words]
        if MISSED in words:
            return "HYPER STAYS: a limit is missed"
        if NOTHING in words or not words:
            return "NOT DECIDED, hyper stays: a result is missing"
        if any(is_wide for _, is_wide in self.words):
            return "NOT DECIDED, hyper stays: a range is too wide"
        return "THE DEFAULT MAY CHANGE"


def judge_case(verdict, server, case, planned, by_engine, keys):
    """All limits of a case. by_engine: engine -> round -> row. keys: limit -> how to read a row."""
    own, base = by_engine.get("pitu-http", {}), by_engine.get("hyper", {})
    if any(not isinstance(r, int) or not 1 <= r <= planned for r in {*own, *base}):
        verdict.add(server, case, "all", NOTHING, "a round that the plan does not have, or one that is there twice")
        return {}
    rounds = [r for r in sorted(base) if r in own]
    if len(rounds) < math.ceil(planned * 3 / 4):
        verdict.add(server, case, "all", NOTHING, f"{len(rounds)} of {planned} pairs")
        return {}
    found = {}
    for limit, read in keys.items():
        pairs = [(read(own[r]), read(base[r])) for r in rounds]
        found[limit] = verdict.ratio(server, case, limit, pairs)
    return found


def collect(found):
    """case -> engine -> round -> row, and what failed or closed in every run, disturbed or not."""
    cases, failed = defaultdict(lambda: defaultdict(dict)), defaultdict(lambda: defaultdict(lambda: [0, 0]))
    for case, number, row in found:
        engine = row["server"].partition(":")[2] or row["server"]
        failed[case][engine][0] += sum(load.get("failed", 0) for load in loads(row))
        failed[case][engine][1] += closed(row)
        if good(row) and answered(case, row):
            again = number in cases[case][engine]
            cases[case][engine][(number, "again") if again else number] = row
    return cases, failed


def orientation(verdict, server, case, engines, read, name):
    for engine, runs in engines.items():
        if engine.startswith("nginx") and runs:
            verdict.lines.append(f"{server:13} {case:36} {name:10} {engine}: {statistics.median(map(read, runs.values())):.1f}, decides nothing")


LOAD_KEYS = {"requests": lambda row: row["rps"], "p99": lambda row: row["p99"]}
PEAKS = {"memory": lambda row: row["peak"]["processes"], "with sockets": lambda row: row["peak"]["sum"]}


def judge_group(verdict, server, plan, found, keys_of, shown=None):
    cases, failed = collect(found)
    results = {}
    for case, planned in plan.items():
        keys = keys_of(case)
        results[case] = judge_case(verdict, server, case, planned, cases[case], keys)
        if cases[case]:
            for limit, own, base in zip(("failed", "closed"), failed[case]["pitu-http"], failed[case]["hyper"]):
                verdict.add(server, case, limit, losses(own, base), f"hyper {base}, pitu-http {own}")
        for name, read in (shown or {}).items() if results[case] else ():
            own, base = cases[case]["pitu-http"], cases[case]["hyper"]
            both = [percent(read(own[number]), read(base[number])) for number in sorted(base) if number in own]
            if both:
                verdict.lines.append(f"{server:13} {case:36} {name:10} {'shown only':14} %.1f%% (%.1f–%.1f)" % interval(both))
        for name, read in {**keys, **(shown or {})}.items():
            orientation(verdict, server, case, cases[case], read, name)
        for engine, runs in cases[case].items():
            peaks = [row["peak"] for row in runs.values() if "peak" in row]
            if peaks:
                middle = [statistics.median(peak[key] for peak in peaks) for key in ("sockets", "application_sockets")]
                verdict.lines.append(f"{server:13} {case:36} sockets    {engine}: {middle[0]:.1f}, of the application {middle[1]:.1f} MiB")
    return results


def judge(folders):
    verdict = Verdict()
    for server in SERVERS:
        folder = folders.get(server)
        for path in sorted(glob(f"{folder}/done/*")) if folder else ():
            step = os.path.basename(path)
            # The usual limit of TCP decides nothing, so neither does a step of it that failed.
            shown = server == "small" and step.startswith("usual-")
            if status(folder, step) != 0 and step != "check.txt" and not shown:
                verdict.add(server, step, "step", NOTHING, "the step failed, see log.txt")
        if folder is None:
            verdict.add(server, "all", "all", NOTHING, "no folder")
        elif server == "small":
            for plan, kind, into in (SMALL, "small", verdict), (USUAL, "usual", Verdict()):
                found = ((row["cell"], row["round"], row) for _, row in rows(folder, kind))
                judge_group(into, server, plan, found, lambda case: {**LOAD_KEYS, **PEAKS})
                if into is not verdict:
                    verdict.lines += [f"{line}  (usual limit of TCP, decides nothing)" for line in into.lines]
        else:
            two(verdict, server, folder)
    return verdict


def two(verdict, server, folder):
    try:
        with open(f"{folder}/check.txt") as file:
            right = file.read().rstrip().endswith("\nDONE")
        ended = status(folder, "check.txt")
        verdict.add(server, "every byte", "check.py", NOTHING if ended is None else MET if right and ended == 0 else MISSED)
    except OSError:
        verdict.add(server, "every byte", "check.py", NOTHING)

    def duel_keys(case):
        keys = dict(LOAD_KEYS)
        # Where memory.py has the same case, only its longer runs count.
        if f"full:{case}" not in MEMORY:
            keys["memory"] = lambda row: row["mem"]
        if case == MIX:
            keys["requests of the uploads"] = lambda row: row["heavy"]["rps"]
            keys["p99 of the uploads"] = lambda row: row["heavy"]["p99"]
        return keys

    # Both parts at a fixed rate count their rounds from 1. The second begins after the 40 of the first.
    second = lambda kind, name: kind in ("rate", "mix") and name.startswith("2")
    duels = ((row["cell"], row["round"] + (40 if second(kind, name) else 0), row) for kind in ("full", "rate", "mix", "line")
             for name, row in rows(folder, kind))
    speed = judge_group(verdict, server, DUELS, duels, duel_keys)
    reloads = ((row["cell"], int(name.partition(".")[0]), row) for name, row in rows(folder, "reload") if row["reloads"])
    # p99 is shown and decides nothing: it follows the host, as the plan says.
    judge_group(verdict, server, RELOADS, reloads, lambda case: {"requests": LOAD_KEYS["requests"]}, {"p99": LOAD_KEYS["p99"]})
    waits = ((row["case"], int(name.partition("_")[0]), row) for name, row in rows(folder, "memory"))
    memory = judge_group(verdict, server, MEMORY, waits, lambda case: PEAKS)
    for case in MAIN:
        a, b = speed[case].get("requests"), memory[f"full:{case}"].get("memory")
        verdict.add(server, case, "MAIN CASE", gain(a, b) if a and b else NOTHING, "10% more requests or 20% less memory")


if __name__ == "__main__":
    result = judge({os.path.basename(os.path.normpath(folder)): folder for folder in sys.argv[1:]})
    print("\n".join(result.lines))
    print()
    for name in (MISSED, OPEN, NOTHING, MET):
        print(f"{name}: {sum(found == name for found, _ in result.words)}")
    print(result.outcome())
    sys.exit(0 if result.outcome() == "THE DEFAULT MAY CHANGE" else 1)
