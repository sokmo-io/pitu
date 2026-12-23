#!/bin/bash
# full.sh <pitu-build>, beside the scripts of bench/https, as a service:
# systemd-run --unit=pitu-default ./full.sh pitu-<name>
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
a=$1@hyper b=$1@pitu-http

date
# Every byte, with a reload each second.
python3 check.py 25 $a,$b h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > check.txt 2>&1
date
python3 duel.py duel.jsonl 16 3 $a,$b,nginx h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h2:1:1000:1,h2:1:8:8,h2:100:8:8,h2:100:1000:1,h1:1:16:1,h1:1:1000:1,h1:100:16:1,h1:100:1000:1,h1:1close:16:1,h2:1close:8:8 > duel.txt 2>&1
python3 duel.py duel.jsonl 16 3 $a,$b h1:1:16:1:5000,h2:1:1000:1:4000,h2:100:8:8:1000,h1:1up100:16:1:1500 >> duel.txt 2>&1
date
full=full:h2:1:1000:1,full:h2:100:1000:1,full:h1:1:1000:1,full:h1:100:1000:1
python3 memory.py memory.jsonl $a,$b sites:1,idle:h1:1000,idle:h2:1000,$full > memory.txt 2>&1
python3 memory.py memory.jsonl $b,$a $full >> memory.txt 2>&1
python3 memory.py memory.jsonl $a,$b $full >> memory.txt 2>&1
date
