"""Processor time of a new connection with one request: connect.py <rounds> <servers> <protocol> <connections>

Servers take turns. The time is that of the server's service, with network packets
that the kernel handles in its name.
"""
import statistics, subprocess, sys

import run
from run import HERE, WEB, group


def used():
    return int(open(f"{group(WEB)}/cpu.stat").readline().split()[1])


def once(server, proto, connections):
    run.start(server)
    before = used()
    client = subprocess.Popen(
        f"ulimit -n 65536; exec taskset -c 1 {HERE}/https-load hold proto={proto} n={connections} size=1",
        shell=True, stdout=subprocess.PIPE, text=True)
    ready, closed = client.stdout.readline().split()
    after = used()
    client.kill()
    client.wait()
    assert (ready, closed) == ("READY", "0")
    return (after - before) / connections


if __name__ == "__main__":
    rounds, servers, proto, connections = sys.argv[1:]
    servers = servers.split(",")
    run.prepare()
    times = {server: [] for server in servers}
    for r in range(int(rounds)):
        turn = r % len(servers)
        for server in servers[turn:] + servers[:turn]:
            times[server].append(once(server, proto, int(connections)))
    run.stop()
    for server, values in times.items():
        print(f"{proto} {server:12} {statistics.median(values):6.0f} us for each connection ({min(values):.0f}–{max(values):.0f})")
    print("DONE")
