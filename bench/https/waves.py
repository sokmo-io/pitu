"""Memory after several waves of clients on the same process: waves.py <cases> <servers>"""
import subprocess, sys, time

import memory, run
from run import HERE

run.prepare()
for case in sys.argv[1].split(","):
    kind, proto, count = case.split(":")
    for server in sys.argv[2].split(","):
        memory.start(server, 1)
        seen = []
        for _ in range(5):
            size = "slow=1 size=1024" if kind == "slow" else "size=1"
            client = subprocess.Popen(f"ulimit -n 65536; exec taskset -c 1 {HERE}/https-load hold proto={proto} n={count} {size}",
                                      shell=True, stdout=subprocess.PIPE, text=True)
            assert client.stdout.readline().startswith("READY")
            during = memory.memory()["pss"]
            # It ends by itself when a connection closes.
            assert client.poll() is None
            client.kill()
            client.wait()
            time.sleep(5)
            seen.append(f"{during:.0f} > {memory.memory()['pss']:.0f}")
        time.sleep(30)
        print(f"{case:14} {server:14} during > after, MiB: {'  '.join(seen)}   30 s later {memory.memory()['pss']:.0f}", flush=True)
run.stop()
