"""Memory of all processes of a server: memory.py <out.jsonl> <servers> <cases>

sites:<n>                 nothing happens
idle:<proto>:<n>          connections that wait after one answer, three seconds later
slow:<proto>:<n>          clients that take 4 KB of a 1 MB answer each second
full:<cell of run.py>     busy connections, and one minute after them

slow and full last until the processes need no more memory, see steady(). A row that
was not steady after the longest time says so. @<ms>:<Mbit/s> behind a case puts the
slow line of run.py between the clients and the server.
"""
import json, re, statistics, subprocess, sys, time

import run
from failures import failures
from run import STATE, VISITORS, WEB, behind, certificate, client, configuration, draw, group, opens, save, sh, unit

# Memory is steady when it stays below this much of its highest value for this many seconds.
MORE, WINDOW = 1.02, 30
# The time of a busy case. If its memory still grows, it runs again for the longest time.
SECONDS = 60
# A slow client needs 256 seconds for its answer, and has to be busy until the end.
LONGEST = 180


def steady(seen):
    """Whether the memory no longer grows, from one value for each second.

    It compares the highest values, because the memory of a busy server goes up and down.
    """
    before, last = seen[:-WINDOW], seen[-WINDOW:]
    return bool(before) and max(last) < MORE * max(before)


def memory():
    now = {"pss": 0.0, "dirty": 0.0, "processes": 0}
    for process in open(f"{group(WEB)}/cgroup.procs").read().split():
        text = open(f"/proc/{process}/smaps_rollup").read()
        for key, name in (("pss", "Pss"), ("dirty", "Private_Dirty")):
            now[key] += int(re.search(rf"^{name}:\s+(\d+)", text, re.M)[1]) / 1024
        now["processes"] += 1
    # What the kernel holds for the sockets, which is not in the numbers above.
    counters = dict(line.split() for line in open(f"{group(WEB)}/memory.stat"))
    now["sockets"] = int(counters["sock"]) / 2**20
    return {key: round(value, 2) for key, value in now.items()}


def start(server, sites, line=""):
    """Start a server with more sites, each with a certificate and an application of its own."""
    names = [f"site{index}.example.com" for index in range(1, sites)]
    for name in names:
        certificate(name)
    run.stop()
    if line:
        draw(line)
    sh(f"rm -f {STATE}/extra-*")
    if server.startswith("nginx"):
        save("extra-nginx.conf", "".join(
            f"upstream {name} {{ server 127.0.0.1:8001; keepalive 32; }}\n"
            f"server {{ listen 127.0.0.1:8443 ssl; server_name {name}; ssl_certificate {STATE}/certs/{name}.crt; "
            f"ssl_certificate_key {STATE}/certs/{name}.key; location / {{ proxy_pass http://{name}; }} }}\n" for name in names))
    elif server.startswith("apache"):
        text = configuration("httpd-https.conf")
        host = text[text.index("<VirtualHost"):]
        # A port for each application, or Apache shares one pool for all.
        save("extra-httpd.conf", "".join(
            host.replace("example.com", name).replace(":8001", f":{8002 + index}") for index, name in enumerate(names)))
    elif server.startswith("caddy"):
        text = configuration("Caddyfile-https")
        host = text[text.index("https://example.com"):]
        save("extra-caddy", "".join(
            host.replace("example.com", name).replace(":8001", f":{8002 + index}") for index, name in enumerate(names)))
    command = run.command(server)
    if server.startswith("pitu"):
        with open(f"{STATE}/pitu-8443.toml", "a") as file:
            file.writelines(f'[[sites]]\nhost = "{name}"\nport = {8002 + index}\nresponse.compress = false\n' for index, name in enumerate(names))
    unit(WEB, 0, command, behind(line))
    opens(8443, VISITORS if line else None)
    time.sleep(3)


def case(server, words, seconds=SECONDS):
    plain, _, line = words.partition("@")
    kind, *rest = plain.split(":")
    start(server, int(rest[0]) if kind == "sites" else 1, line)
    row = {"server": server, "case": words, "before": memory()}
    if kind == "sites":
        return row
    if kind == "full":
        proto, size, connections, streams, *rate = rest
        command = f"load proto={proto} size={size} c={connections} m={streams} rate={rate[0] if rate else 0} warm=5 for={seconds}"
    else:
        command = f"hold proto={rest[0]} n={rest[1]} " + ("slow=1 size=1024" if kind == "slow" else "size=1")
    load = subprocess.Popen(f"ulimit -n 65536; exec {client(line)} {command}", shell=True, stdout=subprocess.PIPE, text=True)
    seen = []
    if kind == "full":
        while load.poll() is None:
            time.sleep(1)
            seen.append(memory())
        row["load"] = json.loads(load.stdout.read())
    else:
        ready, closed = load.stdout.readline().split()
        assert ready == "READY"
        # Until the last connection is as quiet as the first.
        time.sleep(0 if kind == "slow" else 3)
        row["closed"] = int(closed)
        seen.append(memory())
        while kind == "slow" and len(seen) < LONGEST and not steady([now["pss"] for now in seen]):
            time.sleep(1)
            seen.append(memory())
            # It ends by itself when a connection closes.
            assert load.poll() is None
        assert load.poll() is None
        load.kill()
        load.wait()
    row["during"] = max(seen, key=lambda now: now["pss"])
    if kind != "idle":
        # What the sockets hold goes up and down by itself, so one moment says little about them.
        row["usual"] = {key: round(statistics.median(now[key] for now in seen[-WINDOW:]), 2) for key in ("pss", "sockets")}
        row["seconds"], row["steady"] = len(seen), steady([now["pss"] for now in seen])
        if kind == "full" and not row["steady"] and seconds < LONGEST:
            return case(server, words, LONGEST)
    time.sleep(60 if kind == "full" else 5)
    row["after"] = memory()
    return row


def show(row):
    before, during = row["before"], row.get("during")
    line = f"{row['case']:20} {row['server']:20} before {before['pss']:6.1f} MiB (private {before['dirty']:.1f})"
    if during:
        connections = int(row["case"].partition("@")[0].split(":")[3 if row["case"].startswith("full") else 2])
        line += (f"  during {during['pss']:6.1f} (private {during['dirty']:.1f}) and {during['sockets']:.1f} in sockets  after {row['after']['pss']:6.1f}"
                 f"  {(during['pss'] - before['pss']) * 1024 / connections:6.1f} KiB for each connection"
                 f" and {(during['sockets'] - before['sockets']) * 1024 / connections:.1f} in sockets")
    if "usual" in row:
        line += f"  usually {row['usual']['pss']:.1f} and {row['usual']['sockets']:.1f}"
    if not row.get("steady", True):
        line += f"  NOT STEADY after {row['seconds']} s"
    if "closed" in row:
        line += f"  closed {row['closed']}"
    if "load" in row:
        load = row["load"]
        line += f"  {load['rps']}/s p50 {load['p50'] / 1000:.1f} p99 {load['p99'] / 1000:.1f} ms  {failures([load])}"
    print(line + ("  DISTURBED" if row["disturbed"] else ""), flush=True)


if __name__ == "__main__":
    out, servers, cases = sys.argv[1:]
    run.prepare()
    with open(out, "a") as file:
        for words in cases.split(","):
            for server in servers.split(","):
                # A run that the host disturbed is repeated, and stays with a mark.
                for _ in range(4):
                    row = case(server, words)
                    row["disturbed"] = "load" in row and run.disturbed(row["load"])
                    file.write(json.dumps(row) + "\n")
                    file.flush()
                    show(row)
                    if not row["disturbed"]:
                        break
    run.stop()
    print("DONE")
