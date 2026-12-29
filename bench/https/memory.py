"""Memory of all processes of a server: memory.py <out.jsonl> <servers> <cases>

sites:<n>                 nothing happens
idle:<proto>:<n>          connections that wait after one answer, three seconds later
slow:<proto>:<n>          clients that take 4 KB of a 1 MB answer each second
full:<cell of run.py>     busy connections, and one minute after them
"""
import json, re, subprocess, sys, time

import run
from failures import failures
from run import HERE, STATE, WEB, certificate, configuration, group, opens, save, sh, unit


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


def start(server, sites):
    """Start a server with more sites, each with a certificate and an application of its own."""
    names = [f"site{index}.example.com" for index in range(1, sites)]
    for name in names:
        certificate(name)
    run.stop()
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
    unit(WEB, 0, command)
    opens(8443)
    time.sleep(3)


def case(server, words):
    kind, *rest = words.split(":")
    start(server, int(rest[0]) if kind == "sites" else 1)
    row = {"server": server, "case": words, "before": memory()}
    if kind == "sites":
        return row
    if kind == "full":
        proto, size, connections, streams, *rate = rest
        command = f"load proto={proto} size={size} c={connections} m={streams} rate={rate[0] if rate else 0} warm=5 for=20"
    else:
        command = f"hold proto={rest[0]} n={rest[1]} " + ("slow=1 size=1024" if kind == "slow" else "size=1")
    client = subprocess.Popen(f"ulimit -n 65536; exec taskset -c 1 {HERE}/https-load {command}", shell=True, stdout=subprocess.PIPE, text=True)
    if kind == "full":
        seen = []
        while client.poll() is None:
            time.sleep(1)
            seen.append(memory())
        row["during"] = max(seen, key=lambda now: now["pss"])
        row["load"] = json.loads(client.stdout.read())
    else:
        ready, closed = client.stdout.readline().split()
        assert ready == "READY"
        # Until the last connection is as quiet as the first.
        time.sleep(0 if kind == "slow" else 3)
        row["closed"], row["during"] = int(closed), memory()
        # It ends by itself when a connection closes.
        assert client.poll() is None
        client.kill()
        client.wait()
    time.sleep(60 if kind == "full" else 5)
    row["after"] = memory()
    return row


def show(row):
    before, during = row["before"], row.get("during")
    line = f"{row['case']:20} {row['server']:20} before {before['pss']:6.1f} MiB (private {before['dirty']:.1f})"
    if during:
        connections = int(row["case"].split(":")[3 if row["case"].startswith("full") else 2])
        line += (f"  during {during['pss']:6.1f} (private {during['dirty']:.1f}, sockets {during['sockets']:.0f})  after {row['after']['pss']:6.1f}"
                 f"  {(during['pss'] - before['pss']) * 1024 / connections:6.1f} KiB for each connection")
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
