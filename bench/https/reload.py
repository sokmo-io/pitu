"""Change the configuration under load: reload.py <out.jsonl> <rounds> <servers> <cells with a rate>

Each run takes 20 seconds, once without a reload and once with ten.
"""
import json, os, signal, sys, threading, time

import run
from failures import failures
from run import STATE, WEB, group, save, sh


def reload(server, number):
    if server.startswith("nginx"):
        config = f"{STATE}/nginx-8443.conf"
        with open(config, "a") as file:
            file.write(f"# change {number}\n")
        assert sh(f"/usr/sbin/nginx -s reload -c {config}").returncode == 0
        return
    if server.startswith("caddy"):
        config = f"{STATE}/Caddyfile"
        with open(config, "a") as file:
            file.write(f"https://change{number}.example.com:8443 {{\n\tbind 127.0.0.1\n\ttls {STATE}/certs/example.com.crt {STATE}/certs/example.com.key\n}}\n")
        r = sh(f"/usr/bin/caddy reload --adapter caddyfile --config {config} --address unix/{STATE}/caddy.sock")
        assert r.returncode == 0, r.stderr
        return
    if server.startswith("apache"):
        save("extra-httpd.conf", f"# change {number}\n")
        process, way = open(f"{STATE}/httpd.pid").read(), signal.SIGUSR1
    else:
        with open(f"{STATE}/pitu-8443.toml", "a") as file:
            file.write(f'[[sites]]\nhost = "change{number}.example.com"\nport = 8002\n')
        process, way = open(f"{group(WEB)}/cgroup.procs").readline(), signal.SIGHUP
    os.kill(int(process), way)


def measure(server, cell, reloads):
    run.start(server)
    row = {"server": server, "cell": cell, "reloads": reloads}
    load = threading.Thread(target=lambda: row.update(run.load(cell, 2, 20)))
    load.start()
    time.sleep(2.5)
    for number in range(reloads):
        reload(server, number)
        time.sleep(1.9)
    load.join()
    row["disturbed"] = run.disturbed(row)
    return row


if __name__ == "__main__":
    out, rounds, servers, cells = sys.argv[1:]
    run.prepare()
    with open(out, "a") as file:
        for r in range(int(rounds)):
            for cell in cells.split(","):
                for server in servers.split(","):
                    for reloads in (0, 10):
                        # A run that the host disturbed is repeated, and stays with a mark.
                        for _ in range(4):
                            row = measure(server, cell, reloads)
                            row["round"] = r + 1
                            file.write(json.dumps(row) + "\n")
                            file.flush()
                            print(f"{cell:16} {server:16} {reloads:2} reloads  {row['rps']}/s  p50 {row['p50'] / 1000:.2f} p99 {row['p99'] / 1000:.2f} p99.9 {row['p999'] / 1000:.2f} ms  "
                                  f"{failures([row])}  sent again {row['retried']}  connections closed {row['reopened']}{'  DISTURBED' if row['disturbed'] else ''}", flush=True)
                            if not row["disturbed"]:
                                break
    run.stop()
    print("DONE")
