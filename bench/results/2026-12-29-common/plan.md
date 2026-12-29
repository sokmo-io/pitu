# Plan of the second common run

Written on 29 December 2026, before the run. The first common run, of 23 December, measured a Pitu that is gone: its
client for applications changed the next day, and its memory and speed changed with it.

- **Program:** Pitu at commit 5b0efa0, with its default settings. nginx, Apache httpd and Caddy with the configurations
  in `bench/servers`, which are the same as in the first common run.
- **Machines:** two small shared servers, Ubuntu 26.04 and Ubuntu 24.04, each alone with the whole run. The result
  that is published first is the one of Ubuntu 26.04, whatever it says. The other one shows what a second machine changes.
- **Commands:** `full.sh`. No case is left out, added or measured again afterwards. `run.py` and `reload.py` repeat a run
  that the host disturbed, up to three times, and keep the disturbed one with a mark.
- **Speed:** the eight cases of the first common run at full load, seven rounds.
- **Waiting time:** new, 1,000 connections that ask for 1,000 requests a second together. At full load a waiting time
  shows how a server shares out too much work. A site is seldom there.
- **Uploads:** 100 KB, against the three settings of nginx.
- **Memory:** seven cases, three times each.
- **Reloads:** ten in 20 seconds, three rounds. This time every server gets the same change.

## How to judge

Pitu is compared with nginx in the same round, so that both had the same minute of the host. One of them is better in a
case only when it is better in every round that counts. In all other cases there is no clear difference, whatever the
middle says. Memory has three rounds that are not neighbours: there the two ranges must not touch.
