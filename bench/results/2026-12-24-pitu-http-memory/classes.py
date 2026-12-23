"""What the allocator of Pitu holds under load, by size: classes.py <build with stats> <cell> <time s>"""
import json, os, statistics, subprocess, sys, time

import run
from run import HERE, STATE, WEB, group, opens, sh, unit

build, cell, seconds = sys.argv[1:]
run.prepare()
proto, size, connections, streams, *rate = cell.split(":")
for client in ("hyper", "pitu-http"):
    run.stop()
    log = f"{STATE}/{WEB}.log"
    open(log, "w").close()
    server = run.command(f"{build}@{client}")
    server = server.replace("/usr/bin/env ", "/usr/bin/env _RJEM_MALLOC_CONF=stats_interval:100000000,stats_interval_opts:Jx ", 1)
    unit(WEB, 0, server)
    opens(8443)
    time.sleep(0.3)
    load = sh(f"ulimit -n 65536; taskset -c 1 {HERE}/https-load load to=127.0.0.1:8443 group={group(WEB)} proto={proto} "
              f"size={size} c={connections} m={streams} rate={rate[0] if rate else 0} warm=1 for={seconds}")
    text = open(log).read()
    decoder, seen, at = json.JSONDecoder(), [], 0
    while (at := text.find('{"jemalloc"', at)) >= 0:
        try:
            one, at = decoder.raw_decode(text, at)
        except ValueError:
            break
        seen.append(one["jemalloc"])
    print(f"== {client}: {len(seen)} looks, {json.loads(load.stdout)['rps']}/s, mem {json.loads(load.stdout)['mem']}")
    if not seen:
        print(text[-800:])
        continue
    seen = seen[len(seen) // 3:]
    middle = lambda pick: statistics.median(pick(one) for one in seen)
    for key in ("allocated", "active", "metadata", "resident", "mapped", "retained"):
        print(f"   {key:10} {middle(lambda one: one['stats'][key]) / 1024:8.0f} KiB")
    arenas = lambda one: [next(iter(one["stats.arenas"].values()))]
    first = seen[-1]
    page = first["arenas"]["page"]
    for key in ("pactive", "pdirty", "pmuzzy"):
        print(f"   {key:10} {middle(lambda one: arenas(one)[0][key]) * page / 1024:8.0f} KiB")
    print(f"   arenas {first['arenas']['narenas']}, dirty_decay {first['arenas'].get('dirty_decay_ms')}, tcache_max {first['arenas'].get('tcache_max')}")
    merged = arenas(first)[0]
    print("   size: held now (middle) KiB, requests for it in the whole run")
    rows = []
    for index, size_of in enumerate(first["arenas"]["bin"]):
        get = lambda one: arenas(one)[0]["bins"][index]
        rows.append((size_of["size"], middle(lambda one: get(one)["curregs"]) * size_of["size"] / 1024,
                     middle(lambda one: get(one)["curslabs"]) * size_of["slab_size"] / 1024, get(first)["nmalloc"]))
    for index, size_of in enumerate(first["arenas"]["lextent"]):
        if index >= len(merged["lextents"]):
            break
        get = lambda one: arenas(one)[0]["lextents"][index]
        rows.append((size_of["size"], middle(lambda one: get(one)["curlextents"]) * size_of["size"] / 1024, 0, get(first)["nmalloc"]))
    for bytes_, held, slabs, asked in rows:
        if max(held, slabs) >= 12:
            print(f"   {bytes_:9} held {held:7.0f}  slabs {slabs:7.0f}  asked {asked}")
    for key in ("tcache_bytes",):
        print("  ", key, middle(lambda one: arenas(one)[0].get(key, 0)) / 1024)
    json.dump(seen[-1], open(f"{HERE}/m/last-{client}.json", "w"))
run.stop()
