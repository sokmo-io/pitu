"""Small requests of one visitor while others upload on the same processor: neighbour.py <out.jsonl> <rounds> <servers>"""
import json, statistics, sys, threading, time
from collections import defaultdict
import duel, run

out, rounds, servers = sys.argv[1], int(sys.argv[2]), sys.argv[3].split(",")
run.prepare(); run.stop(); run.sh("systemctl stop 'pitu-bench-duel*'")
SMALL = "h2:1:4:2:400"
rows = defaultdict(dict)
with open(out, "a") as file:
    for uploads in ("h2:1up100:8:8", "h2:1up100:8:8:2000"):
        for r in range(rounds):
            order = list(enumerate(servers))
            for i, server in order if r % 2 == 0 else order[::-1]:
                for _ in range(5):
                    duel.start(i, server); time.sleep(0.3)
                    got = {}
                    t = threading.Thread(target=lambda: got.update(up=run.load(uploads, 0.6, 5, duel.PORT + i, duel.name(i))))
                    t.start()
                    small = run.load(SMALL, 1.2, 3, duel.PORT + i, duel.name(i))
                    t.join()
                    row = {"server": server, "uploads": uploads, "round": r, "small": small, "up": got["up"], "disturbed": run.disturbed(small)}
                    file.write(json.dumps(row) + "\n"); file.flush()
                    if not row["disturbed"]:
                        rows[uploads, server][r] = row; break
        base = rows[uploads, servers[0]]
        for server in servers:
            mine = rows[uploads, server]
            m = lambda part, key: statistics.median(x[part][key] for x in mine.values())
            q = lambda part, key: duel.interval([100 * mine[r][part][key] / base[r][part][key] for r in mine if r in base])
            print(f"{uploads:20} {server:22} small {m('small','rps'):.0f}/s p50 {m('small','p50')/1000:.2f} p99 {m('small','p99')/1000:.2f} ms  uploads {m('up','rps'):.0f}/s p99 {m('up','p99')/1000:.1f}  mem {m('up','mem'):.1f}  small p50 {q('small','p50')} p99 {q('small','p99')} uploads rps {q('up','rps')}  runs {len(mine)}", flush=True)
run.sh("systemctl stop 'pitu-bench-duel*'")
print("DONE")
