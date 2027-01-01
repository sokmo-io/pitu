# When an application closes an idle connection

With `pitu-http`, **16 of 600 GETs got 502 before, none after**. All 13 repeats after a write succeeded. Neither client repeated a written POST.

## Before

|Client|Idle|Method|Same|Skipped|Unsent|502|
|---|---:|---|---:|---:|---:|---:|
|pitu-http|5 s|GET|76|159|54|11|
|pitu-http|5 s|POST|84|161|46|9|
|pitu-http|10 s|GET|90|159|46|5|
|pitu-http|10 s|POST|68|159|65|8|
|hyper|5 s|GET|69|149|75|7|
|hyper|5 s|POST|85|148|57|10|
|hyper|10 s|GET|94|151|49|6|
|hyper|10 s|POST|42|147|101|10|

## After

|Client|Idle|Method|Same|Skipped|Unsent|Fresh|502|
|---|---:|---|---:|---:|---:|---:|---:|
|pitu-http|5 s|GET|58|161|70|11|0|
|pitu-http|5 s|POST|77|160|52|0|11|
|pitu-http|10 s|GET|93|162|43|2|0|
|pitu-http|10 s|POST|47|160|77|0|16|
|hyper|5 s|GET|52|150|87|0|11|
|hyper|5 s|POST|77|151|62|0|10|
|hyper|10 s|GET|94|154|47|0|5|
|hyper|10 s|POST|56|146|87|0|11|

The [test](../../crates/pitu/src/server/application/empty/kept_close.rs) sends a GET or four-byte POST after a GET at 15 offsets within ±300 µs of idle close, 20 times each. Scheduling on in-memory streams varies between runs.

**Skipped** and **Unsent** used a spare. Only **Unsent** selected the closing socket first. **Fresh** used a new connection after a write. Every 502 had bytes queued at close. [Allocations](../../bench/results/2027-01-02-idle-close/README.md) stayed level.

```sh
CARGO_INCREMENTAL=0 cargo +1.85 test --offline --locked -j 2 -p pitu --lib kept_close -- --ignored --nocapture
```
