#!/bin/bash
# full.sh, beside the scripts of bench/https, as a service: systemd-run --unit=writes ./full.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
own=pitu-w1base:pitu-http,pitu-w1a:pitu-http,pitu-w1b:pitu-http,pitu-w1ab:pitu-http

date
# Every byte, with a reload each second.
python3 check.py 20 pitu-w1ab,pitu-w1ab:pitu-http h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > check.txt 2>&1
date
python3 duel.py uploads.jsonl 16 3 pitu-w1base,pitu-w1ab,$own,nginx-memory h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h1:1up100:1000:1,h2:1up100:1000:1 > uploads.txt 2>&1
date
python3 duel.py answers.jsonl 8 3 pitu-w1base,pitu-w1ab,pitu-w1base:pitu-http,pitu-w1ab:pitu-http h1:1:16:1,h2:1:8:8,h2:100:8:8 > answers.txt 2>&1
date
