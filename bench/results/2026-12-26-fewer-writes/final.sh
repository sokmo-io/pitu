#!/bin/bash
# final.sh, beside the scripts of bench/https, as a service: systemd-run --unit=writes ./final.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
cases=h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h1:1up100:1000:1,h2:1up100:1000:1

date
uptime
# One engine after the other, because servers with the same program share its memory.
python3 duel.py final-own.jsonl 16 3 pitu-w1base:pitu-http,pitu-w6ab:pitu-http,nginx-memory $cases > final-own.txt 2>&1
date
python3 duel.py final-hyper.jsonl 16 3 pitu-w1base,pitu-w6ab,nginx-memory $cases > final-hyper.txt 2>&1
date
