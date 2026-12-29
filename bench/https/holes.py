"""What the allocator holds a minute after a load: holes.py <servers> <cell of run.py>

Needs heap.so beside it: cc -shared -fPIC -O1 -o heap.so heap.c
"""
import os, sys, time

import run
from failures import failures
from memory import memory
from run import HERE, STATE

servers, cell = sys.argv[1:]
run.prepare()
for server in servers.split(","):
    base = f"{STATE}/heap"
    if os.path.exists(base + ".txt"):
        os.remove(base + ".txt")
    run.start(f"{server}+LD_PRELOAD={HERE}/heap.so+HEAP={base}")
    load = run.load(cell, 5, 20)
    ended = memory()["pss"]
    time.sleep(60)
    after = memory()["pss"]
    open(base + ".ask", "w").close()
    time.sleep(3)
    print(f"{server} {cell} {load['rps']}/s {failures([load])} ended {ended} after {after} trimmed {memory()['pss']}")
    print("".join(line for line in open(base + ".txt") if "trim:" in line), end="", flush=True)
run.stop()
