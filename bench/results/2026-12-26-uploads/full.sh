#!/bin/bash
# full.sh <pitu-build>, beside the scripts of bench/https, as a service:
# systemd-run --unit=uploads ./full.sh pitu-<name>
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
pitu=$1,$1:pitu-http
fair=nginx-memory,nginx-stream

date
# Every byte, with a reload each second.
python3 check.py 25 $pitu h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > check.txt 2>&1
date
python3 duel.py duel.jsonl 16 3 $pitu,nginx,$fair h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h1:1up100:1000:1,h2:1up100:1000:1 > duel.txt 2>&1
date
# Apache and nginx with PHP, for issue 133.
python3 run.py php.jsonl 10 3 6 nginx-php,apache-php h2:1:8:8:500 > php.txt 2>&1
python3 report.py php.jsonl nginx-php >> php.txt 2>&1
date
