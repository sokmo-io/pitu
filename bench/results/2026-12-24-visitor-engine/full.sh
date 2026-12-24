#!/bin/bash
# full.sh <pitu-build>, beside the scripts of bench/https, as a service:
# systemd-run --unit=visitor-engine ./full.sh pitu-<name>
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
a=$1:hyper b=$1:pitu-http

date
# Every byte, with a reload each second.
python3 check.py 25 $a,$b h1:16:1,h1:1000:1 > check.txt 2>&1
date
python3 duel.py duel.jsonl 40 2 $a,$b,nginx h1:1:1000:1,h1:1:16:1,h1:100:16:1,h1:100:1000:1,h1:1024:16:1,h1:1up100:16:1,h1:1up100:1000:1,h1:1chunk100:16:1,h1:1close:16:1 > duel.txt 2>&1
python3 duel.py duel.jsonl 40 2 $a,$b h2:1:8:8 >> duel.txt 2>&1
python3 duel.py duel.jsonl 16 4 $a,$b h1:1:16:1:5000,h1:1:1000:1:2000,h1:100:16:1:1000,h1:1up100:16:1:1500 >> duel.txt 2>&1
date
for round in 1 2 3 4 5 6 7 8 9; do
    if [ $((round % 2)) = 1 ]; then order=$a,$b; else order=$b,$a; fi
    [ $((round % 3)) = 0 ] && order=$order,nginx
    python3 memory.py memory.jsonl $order idle:h1:5000,slow:h1:200
done > memory.txt 2>&1
date
python3 connect.py 9 $a,$b,nginx h1 1000 > connect.txt 2>&1
date
