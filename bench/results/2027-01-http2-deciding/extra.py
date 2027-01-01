"""What the scripts of bench/https do not have, for full.sh. It lies beside them.

extra.py memory <out.jsonl> <servers> <cases>
    memory.py, and for each row the highest value of the processes, of the sockets and of
    their sum while the case ran ("peak"), and the sockets of the application.
extra.py rate <out.jsonl> <rounds> <time s> <servers> <cells>
    duel.py for a server that is not full, with calm() in place of its rule for a disturbed run.
extra.py reloads <out.jsonl> <servers> <cells>
    One round of reload.py, also with calm().
extra.py mix <out.jsonl> <rounds> <time s> <servers> <small cell> <heavy cell>
    Two loads at the same time. The row is that of the small one, "heavy" has the other.
extra.py small <out.jsonl> <rounds> <time s> <servers> <cells>
    A server with one processor. LOAD=<user@machine> runs the load over SSH, with https-load
    in the home folder there, and reaches this server at the private address SELF. Neither is in
    the rows. The web server and the application share the processor.
"""
import json, os, socket, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor

import duel
import memory as measure
import reload
import run

plain_memory, plain_start, plain_unit = measure.memory, measure.start, run.unit


class Peak:
    """The highest values since the server started."""

    def __init__(self):
        self.seen = []

    def look(self):
        now = plain_memory()
        with open(f"{run.group(run.APP)}/memory.stat") as file:
            counters = dict(line.split() for line in file)
        self.seen.append((now["pss"], now["sockets"], now["pss"] + now["sockets"], int(counters["sock"]) / 2**20))
        return now

    def row(self):
        names = ("processes", "sockets", "sum", "application_sockets")
        return {name: round(max(values), 2) for name, values in zip(names, zip(*self.seen))}


def calm(row):
    """At a fixed rate the host does more harm than at full load: with 1% of our time away, p99 is
    that of the host. The two values can lie on either side of the usual limits, so the sum counts."""
    return row["core_steal"] + row["load_steal"] <= 1


def write(file, row):
    file.write(json.dumps(row) + "\n")
    file.flush()


def turns(rounds, servers):
    """A B C, then C B A."""
    for r in range(rounds):
        for server in servers if r % 2 == 0 else servers[::-1]:
            yield r + 1, server


def memory(out, servers, cases):
    peak = Peak()

    def start(*words):
        # A case that was not steady starts again, and only that run counts.
        peak.seen.clear()
        plain_start(*words)

    measure.memory, measure.start = peak.look, start
    run.prepare()
    with open(out, "a") as file:
        for words in cases.split(","):
            for server in servers.split(","):
                for _ in range(4):
                    row = measure.case(server, words)
                    row["peak"] = peak.row()
                    row["disturbed"] = "load" in row and run.disturbed(row["load"])
                    write(file, row)
                    measure.show(row)
                    if not row["disturbed"]:
                        break


def rate(out, rounds, seconds, servers, cells):
    duel.disturbed = lambda row: not calm(row)
    run.prepare()
    with open(out, "a") as file:
        for cell in cells.split(","):
            duel.compare(cell, int(rounds), seconds, servers.split(","), file)
    run.sh("systemctl stop 'pitu-bench-duel*'")


def reloads(out, servers, cells):
    reload.prepare()
    with open(out, "a") as file:
        for cell in cells.split(","):
            for server in servers.split(","):
                for number in (0, 10):
                    for _ in range(4):
                        row = reload.measure(server, cell, number)
                        row["round"], row["disturbed"] = 1, not calm(row)
                        write(file, row)
                        if not row["disturbed"]:
                            break


def mix(out, rounds, seconds, servers, small, heavy):
    run.prepare()
    with open(out, "a") as file, ThreadPoolExecutor(2) as both:
        for number, server in turns(int(rounds), servers.split(",")):
            for _ in range(5):
                run.start(server)
                loads = [both.submit(run.load, cell, 2, seconds) for cell in (small, heavy)]
                row, other = [load.result() for load in loads]
                row = {"server": server, "cell": f"{small}+{heavy}", "round": number, **row, "heavy": other}
                row["disturbed"] = not (calm(row) and calm(other))
                write(file, row)
                if not row["disturbed"]:
                    break


def processor():
    """Ticks of the only processor: busy, given to other machines, all."""
    with open("/proc/stat") as file:
        user, nice, system, idle, waiting, hard, soft, steal = map(int, file.readline().split()[1:9])
    busy = user + nice + system + hard + soft
    return busy, steal, busy + steal + idle + waiting


def available():
    with open("/proc/meminfo") as file:
        return next(int(line.split()[1]) / 1024 for line in file if line.startswith("MemAvailable"))


def small(out, rounds, seconds, servers, cells):
    machine, address = os.environ["LOAD"], os.environ["SELF"]
    assert os.cpu_count() == 1, "this is for a server with one processor"
    # The scripts put the application on the second processor, and here is none.
    run.unit = lambda name, core, *words: plain_unit(name, 0, *words)
    run.prepare()
    with open(out, "a") as file:
        for cell in cells.split(","):
            proto, size, connections, streams, *rate = cell.split(":")
            load = (f"ulimit -n 65536; exec timeout -k 5 {int(seconds) + 65} taskset -c 1 ./https-load load to={address}:8443 proto={proto} size={size} "
                    f"c={connections} m={streams} rate={rate[0] if rate else 0} warm=5 for={seconds}")
            for number, server in turns(int(rounds), servers.split(",")):
                for _ in range(5):
                    run.stop()
                    command = run.command(server)
                    name = "nginx-8443.conf" if server.startswith("nginx") else "pitu-8443.toml"
                    with open(f"{run.STATE}/{name}") as config:
                        text = config.read()
                    run.save(name, text.replace("127.0.0.1:8443", f"{address}:8443"))
                    run.unit(run.WEB, 0, command)
                    for _ in range(100):
                        try:
                            socket.create_connection((address, 8443), 1).close()
                            break
                        except OSError:
                            time.sleep(0.05)
                    time.sleep(0.5)
                    peak, lowest, before = Peak(), available(), processor()
                    client = subprocess.Popen(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", machine, load], stdout=subprocess.PIPE, text=True)
                    # A load that never ends would keep the changed setting of Linux for ever.
                    latest = time.monotonic() + int(seconds) + 90
                    while client.poll() is None:
                        if time.monotonic() > latest:
                            client.kill()
                            client.wait()
                            sys.exit("the load did not end in time")
                        time.sleep(1)
                        peak.look()
                        lowest = min(lowest, available())
                    busy, steal, everything = (now - then for now, then in zip(processor(), before))
                    result = json.loads(client.stdout.read())
                    # The load tool read the processors of its own machine. Its own is the second.
                    keep = {key: value for key, value in result.items() if not key.startswith(("core_", "web_", "user_", "system_", "soft_", "mem"))}
                    row = {"server": server, "cell": cell, "round": number, **keep, "peak": peak.row(), "available": round(lowest, 1),
                           "busy": round(100 * busy / everything, 1), "steal": round(100 * steal / everything, 1)}
                    row["disturbed"] = row["steal"] + row["load_steal"] > 1 if rate else row["steal"] > 1.5 or row["load_steal"] > 3
                    write(file, row)
                    if not row["disturbed"]:
                        break


if __name__ == "__main__":
    {"memory": memory, "rate": rate, "reloads": reloads, "mix": mix, "small": small}[sys.argv[1]](*sys.argv[2:])
    run.stop()
    print("DONE")
