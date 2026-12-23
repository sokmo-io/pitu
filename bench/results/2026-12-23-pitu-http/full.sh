#!/bin/bash
# The full comparison, in the parts in which it ran. Put it beside the scripts
# of bench/https and run it as a service, so that a lost connection loses nothing:
# systemd-run --unit=pitu-a71 ./full.sh
cd "$(dirname "$0")" || exit 1
export PYTHONUNBUFFERED=1
a=pitu-a71@hyper b=pitu-a71@pitu-http

speed() {
  # Every byte, with a reload each second.
  python3 check.py 25 $a,$b h1:16:1,h1:1000:1,h2:8:8,h2:1000:1 > check.txt 2>&1
  date
  # A B B A, 16 rounds of 3 seconds.
  python3 duel.py duel.jsonl 16 3 $a,$b h2:1:1000:1,h2:1:8:8,h2:100:8:8,h2:100:1000:1,h1:1:16:1,h1:1:1000:1,h1:100:16:1,h1:100:1000:1,h1:1up100:16:1,h2:1up100:8:8,h1:1close:16:1,h2:1close:8:8,h1:1:16:1:5000,h2:1:1000:1:4000,h2:100:8:8:1000,h1:1up100:16:1:1500 > duel.txt 2>&1
  date
}

memory() {
  # At rest, under load and a minute later.
  cases=sites:1,idle:h1:1000,idle:h2:1000,full:h2:1:1000:1,full:h2:100:1000:1,full:h1:1:1000:1,full:h1:100:1000:1
  python3 memory.py memory.jsonl $a,$b $cases > memory.txt 2>&1
  date
}

reload() {
  for order in $a,$b $b,$a; do python3 reload.py reload.jsonl 1 $order h1:1:100:1:2000,h2:1:100:1:2000; done > reload.txt 2>&1
  date
}

date
case "${1:-all}" in
  all) speed; memory; reload ;;
  *) "$1" ;;
esac
