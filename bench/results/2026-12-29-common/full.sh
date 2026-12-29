#!/bin/bash
# The second common run, beside the scripts of bench/https, as a service:
# systemd-run --unit=pitu-common ./full.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
all=nginx,pitu-main,apache,caddy
speed=h1:1:16:1,h1:1:1000:1,h1:100:16:1,h1:100:1000:1,h2:1:8:8,h2:1:1000:1,h2:100:8:8,h2:100:1000:1
uploads=h1:1up100:16:1,h2:1up100:8:8

# What else runs on this test server would take time from the four.
others=$(systemctl list-units --type=service --state=running --no-legend --plain | awk '{print $1}' |
  grep -E '^(sokmo-|caddy|nginx|mariadb|mysql|postgresql@|pitu-bench)')
systemctl stop $others
trap 'systemctl start $(echo "$others" | grep -v pitu-bench)' EXIT

date
for n in 1 2 3; do python3 memory.py memory.jsonl $all sites:1,idle:h1:1000,idle:h2:1000,full:h2:1:1000:1,full:h2:100:1000:1,full:h1:1:1000:1,full:h1:100:1000:1; done > memory.txt 2>&1
date
python3 run.py steady.jsonl 7 3 6 $all h1:1:1000:1:1000,h2:1:1000:1:1000 > steady.log 2>&1
python3 report.py steady.jsonl nginx > steady.txt 2>&1
date
python3 run.py uploads.jsonl 7 3 6 nginx,pitu-main,nginx-memory,nginx-stream $uploads > uploads.log 2>&1
python3 report.py uploads.jsonl nginx > uploads.txt 2>&1
date
python3 reload.py reload.jsonl 3 $all h1:1:100:1:2000,h2:1:100:1:2000 > reload.txt 2>&1
date
python3 run.py speed.jsonl 7 3 6 $all $speed > speed.log 2>&1
python3 report.py speed.jsonl nginx > speed.txt 2>&1
date
echo finished
