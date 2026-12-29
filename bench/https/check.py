"""Look at every byte of every answer: check.py <time s> <servers> <proto:connections:requests at once>

Each request has a number, and the bytes of its answer and its upload follow from
that number. The application checks what arrives there, and the client checks what
comes back. The configuration changes once a second, and some clients leave in the
middle of an answer. The answers have a length, chunks, or end with the connection.
"""
import json, subprocess, sys, threading, time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import run
from reload import prepare, reload
from run import APP, HERE, STATE, WEB, sh


def change(server, done):
    count = 0
    start = time.monotonic()
    while not done.wait(start + count + 1 - time.monotonic()):
        reload(server, count)
        count += 1
    return count


def check(server, command):
    done = threading.Event()
    with ThreadPoolExecutor(max_workers=1) as worker:
        changes = worker.submit(change, server, done)
        try:
            client = subprocess.run(command, shell=True, capture_output=True, text=True)
        finally:
            done.set()
        # A failed reload must fail the check even when every byte was right.
        return client, changes.result()


if __name__ == "__main__":
    seconds, servers, cells = sys.argv[1:]
    prepare()
    broken = 0
    for cell in cells.split(","):
        proto, connections, streams = cell.split(":")
        for server in servers.split(","):
            run.start(server)
            log = Path(STATE, APP + ".log")
            seen = log.read_text()
            client, reloads = check(server, f"ulimit -n 65536; exec taskset -c 1 {HERE}/https-load check "
                                    f"to=127.0.0.1:8443 proto={proto} c={connections} m={streams} for={seconds}")
            assert client.returncode == 0, client.stderr[-500:]
            row = json.loads(client.stdout)
            broken += row["failed"]
            print(json.dumps({"server": server, "cell": cell, "reloads": reloads, **row}))
            print(client.stderr[-2000:], end="")
            # An upload that broke after its answer is only seen there.
            complaints = log.read_text()[len(seen):]
            broken += len(complaints.splitlines())
            print(complaints, end="", flush=True)
            state = sh(f"systemctl is-active {WEB}").stdout.strip()
            assert state == "active", f"the server is {state}"
    print("DONE" if broken == 0 else f"{broken} BROKEN")
    if broken:
        sys.exit(1)
