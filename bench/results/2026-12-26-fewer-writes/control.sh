#!/bin/bash
# control.sh, beside the scripts of bench/https, as a service: systemd-run --unit=writes ./control.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
date
python3 duel.py control.jsonl 24 3 pitu-w2ab:pitu-http,pitu-w6ab:pitu-http h2:1up100:8:8 > control.txt 2>&1
date
python3 small.py pitu-w1base:pitu-http,pitu-w6ab:pitu-http h2:1up100:8:8 > small.txt 2>&1
date
