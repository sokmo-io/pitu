#!/bin/bash
# second.sh, beside the scripts of bench/https, as a service: systemd-run --unit=writes ./second.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
cases=h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h1:1up100:1000:1,h2:1up100:1000:1

date
python3 check.py 20 pitu-w2ab,pitu-w2ab:pitu-http h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > check-2.txt 2>&1
date
# One engine after the other, because servers with the same program share its memory.
python3 duel.py hyper.jsonl 16 3 pitu-w1base,pitu-w2ab,nginx-memory $cases > hyper.txt 2>&1
date
python3 duel.py own.jsonl 16 3 pitu-w1base:pitu-http,pitu-w2a:pitu-http,pitu-w1b:pitu-http,pitu-w2ab:pitu-http,nginx-memory $cases > own.txt 2>&1
date
