# Engine prototypes and local benchmarks

**Experimental and unpublished.** This crate holds the evidence for choosing hyper as Pitu's engine in [RFC 0002](../docs/rfcs/0002-engine.md), and lets anyone repeat the comparison with Pingora. It is not the server.

`pitu-hyper` and `pitu-pingora` serve the same data path: HTTP/1.1 and HTTP/2 over TLS, host and alias routing, the `www` redirect, a streaming proxy to `127.0.0.1`, replaced forwarding headers and a release switch. They share the routing, header and release code in `src/`. Only `src/hyper_engine.rs` and `src/pingora_engine.rs` differ.

## Build and test

Pingora compiles zlib-ng, so building this crate needs CMake and a C compiler. The default workspace members do not.

```sh
cargo test --locked -p pitu-bench
```

`tests/engines.rs` runs every scenario against both prototypes over HTTP/1.1 and HTTP/2.

## Instructions per warm request

On Linux with Valgrind installed and the dependencies cached, run from the repository root.

```sh
bench/instructions.sh
bench/instructions.sh h2-upload
```

The table compares `pitu-http` with hyper for a small answer, a large answer and an upload over HTTP/1.1 and HTTP/2. The ratio is `pitu-http` divided by hyper. Give a case name from the table to see the 25 functions that execute the most instructions themselves in the `pitu-http` run.

Each run starts with four requests on one connection in memory. The difference between two runs divided by the extra requests leaves out startup. For both engines, the count includes the visitor's side of the exchange and the check of the answer.

The count leaves out the kernel, waiting, memory use and cache misses. Never report it as speed. Use the [HTTPS benchmarks](#https-on-one-small-server) for that.

## Switch a release by hand

Each prototype listens on a Unix socket that only its user can open. One line asks for a switch, for example with `nc -U control.sock`:

```text
switch example.com 8101
```

| Answer | Meaning |
| --- | --- |
| `switched 0` | The candidate is active. The number counts requests still on the old release. |
| `rejected <reason>` | The candidate failed `/up` and received no traffic. |
| `rolled-back 0 <reason>` | `/up` failed through the public route, so the old release is active again. |

## Benchmarks

```sh
ulimit -n 10240
cargo build --release --locked -p pitu-bench
target/release/bench throughput h1
```

| Scenario | Measures | Related to |
| --- | --- | --- |
| `throughput` | Requests per second with 64 concurrent requests | S1 |
| `latency` | p50, p99 and p99.9 at 5,000 req/s | S1 |
| `handshakes` | Requests per second with a new connection and full TLS handshake each | S2 |
| `connections` | Latency at 5,000 req/s over 1,000 connections, memory under that load | S3 |
| `sites` | Latency at 5,000 req/s over 20 sites, answers from the wrong site | S4 |
| `memory` | Resident memory when idle and with 1,000 connections, 20 sites | S3, S4 |
| `switch` | Failed requests during four switches at 500 req/s, time until each takes effect | S5, S6 |
| `cold-start` | Process start to the first response over TLS | S7 |
| `cross-check` | Throughput and latency again, measured with [`oha`](https://github.com/hatoo/oha) | S1 |

The second argument is `h1` or `h2`. Every command prints tab-separated values for each run, then a median and range. The options `--warm-up`, `--duration` (both in seconds) and `--servers hyper,nginx` change a run.

nginx and Caddy join the comparison if they are on the path. Each runs with its own configuration and directory, away from any other copy on the machine. For them, `switch` means a configuration reload, which has no health check. The prototypes cannot reload their configuration, so S6 covers only nginx and Caddy.

`cargo run --release -p pitu-bench --bin visitor` is a first look at the connection for visitors in `pitu-http` beside the server of hyper, without a proxy and TLS. It only shows a direction.

A run checks itself:

- `failed` counts requests without a complete 200 response, and each distinct error is printed. Outside `switch`, any failure ends the run with `INVALID` and an error status.
- `app_connections` counts connections the application accepted while measuring. A number far above the concurrent requests means that a proxy does not reuse connections, which can use up the machine's ports.
- `generator_busy_pct` shows on Linux how busy the machine that sends requests was. Near 100, the result describes that machine and not the server.
- `server_steal_pct` and `generator_steal_pct` show on Linux how much processor time the host gave to other virtual machines. Distrust runs where it is more than a few percent or differs between servers.
- `cross-check` repeats the measurement with a second tool. The two should agree.
- Each case waits until fewer than 1,000 sockets are in `TIME_WAIT`, for at most a minute.

### How each server is set up

The templates in [`servers/`](servers) explain every setting that differs from a default. The aim is the same work and the same limits for all four.

| Setting | Prototypes | nginx | Caddy |
| --- | --- | --- | --- |
| Threads that serve traffic | 2 | 2 worker processes | `GOMAXPROCS=2` |
| Idle connections to the application | 1,024 | 1,024 for each site and worker | 1,024 for each site (default 32) |
| Idle time of those connections | 30 s | 30 s (default 60 s) | 30 s (default 2 min) |
| Requests on one connection | No limit | No practical limit (default 1,000) | No limit |
| Key exchange | X25519, P-256 | The same | The same |
| Certificates | ECDSA P-256 | The same files | The same files |
| `X-Forwarded-For`, `-Host` and `-Proto` | Replaced | Replaced | Replaced |
| Unknown host | Refused | Refused | Refused |
| Access log | None | Off | Off (default) |
| Accepting connections | One listener | One listener for each worker on Linux (`reuseport`) | One listener |

Some differences remain. The prototypes also remove other headers that could forge an address, such as `Forwarded`, and set `X-Forwarded-Port`, as does nginx here. Go chooses the TLS 1.3 cipher itself, so Caddy may use AES-128 where the others follow the client and use AES-256. nginx keeps its default response buffering, while the others stream.

P-384 is left out on purpose. A rustls server prefers it to X25519 for every client that knows it, in whatever order the groups are listed. That costs an extra round trip and several times the processor time. The first lines of each scenario print what each server negotiated.

## Two machines

Results on one machine over loopback are **preliminary**: the client, the server and the application compete for it. They cannot show that Pitu meets the [published targets](../docs/benchmarks.md#targets). Those need the [documented test bed](../docs/benchmarks.md#test-bed), which these scripts set up on two fresh Ubuntu 26.04 machines in one private network:

1. On each machine, run [`linux/setup.sh`](linux/setup.sh) as root with its role, `server` or `load`, and the private network. It installs pinned releases of Caddy and `oha`, the current stable nginx, and a firewall that leaves only SSH public.
2. On the load generator, run `rustup default stable`, then `cargo build --release --locked -p pitu-bench`. Copy `bench` to `~/pitu-bench/` there. Copy `bench`, `pitu-hyper`, `pitu-pingora` and `linux/run.sh` to one directory on the server.
3. Let the server sign in to the load generator over SSH with a key made for this run. Connect once by hand to accept its host key.
4. On the server, set `PITU_BENCH_COMMIT` to the commit you built and start `./run.sh <server address> <user@load generator> results` inside `tmux`. `WARM_UP=2 DURATION=5` makes a quick trial. The full run warms up for 30 s and measures for 60 s, three times for each server and scenario, which takes about three hours.
5. Copy `results/` away and delete both machines.

Everything except the load runs on the server, so the harness can start processes and read their memory. Load runs on the other machine through `bench load`. `cold-start` and `memory` use a client on the server, because neither depends on where the client is. The scripts replace both addresses in the results.

Raw output is in [`results/`](results), and the [comparison](../docs/research/engine-prototypes.md#clean-results) explains it. The first [run on two machines](../docs/research/engine-prototypes.md#linux-results) is from 22 December 2026.

## HTTPS on one small server

[`https/`](https) compares Pitu itself with nginx, Apache httpd and Caddy as an HTTPS proxy, on one Linux machine with two processors. The web server has one processor to itself. The application and the load share the other, and do so little for each request that the web server is the one that is busy. That gives up the network and more than one processor for a comparison that anyone can repeat in minutes.

The load tool is a program of this crate, `https-load`. It sends the headers of a browser, and the application answers with those of a Laravel page. Copy it with `https/*` and `servers/*-https.*` to one directory on the server, together with builds of Pitu named `pitu-<name>`. nginx comes from nginx.org, Caddy from its own packages and Apache from Ubuntu's `apache2` package, with none of them running as a service on port 8443. Apache can also stay out of the system: unpack `apache2-bin`, `apache2-data`, `libapr1t64` and `libaprutil1t64` with `dpkg-deb -x` into a folder `apache` beside the scripts. Then, as root:

```sh
python3 run.py results.jsonl 5 3 6 nginx,pitu-main,apache,caddy h1:1:16:1,h2:1:1000:1
python3 report.py results.jsonl nginx
```

A cell is the protocol, the size of an answer in KB, the connections and the requests at once on each. A fifth number asks for a fixed rate of requests per second. `1close` in place of the size is an answer of 1 KB after which the application closes its connection, `1up100` an upload of 100 KB with an answer of 1 KB, and `1chunk100` the same without a length: over HTTP/1.1 in chunks of 16 KB. `pitu-main@pitu-http` is the build `pitu-main` with that [`application_client`](../docs/configuration.md#the-client-for-applications), and `pitu-main:pitu-http` with that [`visitor_engine`](../docs/configuration.md#the-engine-for-visitors). `pitu-main@hyper:pitu-http` sets both.

`h2:100:8:4@40:100` is the cell `h2:100:8:4` over a [slow line](#a-slow-line). `run.py`, `duel.py` and `memory.py` take it.

| Script | Measures |
| --- | --- |
| `run.py` | Each server alone, started again for each run |
| `report.py` | Medians of `run.py`, and ratios of runs that are neighbours |
| `duel.py` | Small differences between builds or settings, which take turns every few seconds (A B B A) and start again before each run |
| `check.py` | Every byte of every answer and upload, while the configuration changes and clients leave |
| `compression.py` | What gzip at level 4 costs nginx and Pitu, and what zstd costs Pitu: processor time and bytes of an answer, and memory. It serves the files in a folder `files` beside it, through an application ([last run](results/2026-12-30-compression/README.md)) or, with `PUBLIC=1`, from the web server itself ([last run](results/2026-12-30-file-copies/README.md)) |
| `memory.py` | Memory of all processes, and of their sockets beside it: quiet, busy and slow connections, 400 sites, and one minute after the load |
| `waves.py` | Whether memory grows when the same clients come again and again |
| `reload.py` | Latency and lost requests while the configuration changes ten times |
| `holes.py` | What the allocator holds a minute after a load, and what a trim leaves |
| `connect.py` | Processor time of a new connection with one request |
| `profile.sh` | Processor time by function, and system calls (needs `perf`) |

`reload.py` and `check.py` add `change.example.com` before the first reload and remove it before the next, then repeat. It has its own certificate and points to the application on port 8001. All HTTP load stays on `example.com`.

After each reload the scripts check that `example.com` still presents its certificate. For the extra name, fresh TLS connections to Pitu, nginx and Apache must get the extra certificate after an addition. After removal, Pitu and nginx must refuse the name and Apache must return the original certificate. For Caddy the scripts read the active host names from its admin socket. A run stops without a result if the server does not confirm the change.

- `planned` is the fixed rate times the requested seconds after warm-up, rounded to a whole request. Without a fixed rate it is `null`. The client refuses a non-finite product before warm-up. The target does not limit how many requests the client can send.
- `sent` counts requests first sent after warm-up. The client counts a send when it flushes the request over HTTP/1.1 or the headers over HTTP/2. Retries keep the original send. When the run stops, `sent` equals `answered` (complete answers) plus `failed` plus `open` (still waiting, including retries).
- `connection_errors` lists errors by reason, including read, write and flush errors even when the client retries. A clean close adds no error. Reports show the total beside `failed` and flag a mix of rows with and without `sent`. Older rows include failures to connect in `failed`.
- `done` still counts all answers completed during the measurement, including those to requests sent during warm-up. It is the count used for throughput and latency. Older files lack the new counts, so a missing count is unknown.
- `core_us` is all the time that the server's processor was busy for each request, also with network packets. It is the best measure here, because it does not depend on how fast the load is.
- `connect.py`, `memory.py` and `waves.py` hold connections open. If the server closes one of them, the load tool ends with an error and the script stops, because the numbers would be those of fewer connections.
- A run is repeated if the host gave more than 1.5% of the server's processor, or more than 3% of the load tool's, to other machines.
- [`servers/nginx-https.conf`](servers/nginx-https.conf), [`httpd-https.conf`](servers/httpd-https.conf), [`Caddyfile-https`](servers/Caddyfile-https) and [`pitu-https.toml`](servers/pitu-https.toml) say why a setting differs from its default. Pitu has no access log yet, so it is off everywhere. The servers `nginx-log` and `apache-log` show what a log costs.
- `memory.py` with `sites:<n>` gives each of the four servers that many sites, each with a certificate and an application of its own.
- `memory.py` measures `full:` and `slow:` until the processes need no more memory: for 30 seconds in a row, no value is 2% or more above the highest one before. A busy case takes 60 seconds, and if that is not enough, it runs again on a fresh server for 180, and only that run is kept. A slow case ends as soon as it is steady, after 180 seconds at most, because the clients have their whole answer after 256. If the memory still grew then, `steady` is false in the row and the summary says `NOT STEADY`. Growth of less than 2% in 30 seconds is not seen. `seconds` is the time that was measured, and `during` the highest value in it. Rows without `steady` are from before 31 December 2026 and measured 20 seconds of load, or one moment with slow clients.
- The kernel holds the memory of the sockets. The summary shows it beside that of the processes, at the same moment, and never adds the two. It has no part in the rule above. It goes up and down by itself, so `usually` gives the median of both over the last 30 seconds. Compare that one, and over at least six rounds. The kernel counts it in steps, so a few connections can show 0.
- `slow:h1:<n>` and `slow:h2:<n>` are clients that read 4 KB of a 1 MB answer each second. Over HTTP/2 they open the windows of a browser, 6 MB for the answer, so the full socket holds the server back and not flow control.

### A slow line

`@<ms>:<Mbit/s>` behind a cell puts a line with a delay and a limit between the load and the server, with `tc netem`:

```sh
python3 run.py line.jsonl 5 5 20 nginx,pitu-main h2:100:8:4,h2:100:8:4@40:100
python3 memory.py line-memory.jsonl nginx,pitu-main slow:h2:200@40:100
```

The first number is the time for the way there and back, half of it in each direction. The second is what the line carries in each direction, for **all visitors together**. Each end is a network namespace of its own. The web server and an application for it are at one end and reach each other over the loopback device there, without a delay. The network of the machine does not change. The namespaces belong to two services that end with the script, also when it is killed, and the line, its rules, the server and the load go with them. It needs `nsenter`, `setpriv`, `ip`, `tc` and the kernel module `sch_netem`.

- When the line is full, every server answers as many requests as fit through it. Look at latency and memory then, or ask for a fixed rate.
- It loses no packets and its queue has room for 100,000, so it does not show what loss does, or the short queue of a real router. It is not one slow line for each visitor either: `slow:` is closer to that.
- Compare `core_us` only between runs over the same line. The line itself takes processor time, also on the processor of the server, and the firewall of the machine does not see its packets.
- Give it time to warm up. Many TLS handshakes over a slow line take seconds.

The [comparison of the two clients](../docs/research/engine-prototypes.md#pitu-http-against-hyper) used `duel.py`, `check.py`, `memory.py` and `reload.py`. [`full.sh`](results/2026-12-24-pitu-http-default-2/full.sh) has the commands of the last run. The [comparison of the two engines for visitors](../docs/research/engine-prototypes.md#the-engine-for-visitors-against-hyper) has its own [`full.sh`](results/2026-12-24-visitor-engine/full.sh), and [`judge.py`](results/2026-12-24-visitor-engine/judge.py) beside it reads the limits.

The nginx of the benchmark keeps its temporary files in `nginx-files` beside the scripts, so an nginx that is installed on the machine keeps its own folders.

### Uploads

By default nginx reads a whole upload before it asks the application, and writes one that does not fit in its buffer of two memory pages to a file. Pitu passes an upload on as it arrives. So one row for nginx is not enough, and there are three:

| Server | Setting | An upload |
| --- | --- | --- |
| `nginx` | None, the default | Goes to a file first. This is what most people have |
| `nginx-memory` | `client_body_buffer_size 128k` | Up to 128 KB waits in memory until it is complete |
| `nginx-stream` | `proxy_request_buffering off` | Goes to the application as it arrives, which is the same work as Pitu's |

**The fair comparison is with the faster of `nginx-memory` and `nginx-stream`**, whichever that is in a case. Neither writes to a disk, and Pitu does not either. The default stays in the table under its own name, because it is what a site gets that changes nothing. A lead over the default alone is not a lead over nginx. [In the first full run](../docs/research/engine-prototypes.md#uploads-against-three-settings-of-nginx) `nginx-memory` was faster than Pitu in every case. Measure all of them in one session:

```sh
python3 duel.py uploads.jsonl 10 3 pitu-main,nginx,nginx-memory,nginx-stream h1:1up100:16:1,h2:1up100:8:8,h1:1chunk100:16:1,h2:1chunk100:8:8,h1:1up100:1000:1
```

- To see whether nginx uses a file, set its `error_log` to `warn`. It then writes a line for each one, so only do that outside a measurement. The benchmark ran with `warn` until 26 December 2026, and so the nginx of the earlier upload results also wrote those lines.
- The application does not copy its answers since the same day. Compare results only with those of the same session.

### PHP behind nginx and Apache

The servers `nginx-php` and `apache-php` answer from PHP-FPM in place of the application. Both have a front controller, as Laravel has, and open a connection to PHP-FPM for each request, which is the default of both. [`index.php`](https/index.php) sends the same page as the application of `https-load`, without a framework. The scripts start PHP-FPM 8.5 with [`php-fpm.conf`](servers/php-fpm.conf): 8 processes on the processor of the application.

The [first run](../docs/research/engine-prototypes.md#php-behind-nginx-and-apache) used these cells, at a fixed rate that both answer easily and then at full load:

```sh
python3 run.py php.jsonl 4 3 6 nginx-php,apache-php h1:1:16:1:500,h2:1:8:8:500,h1:1:16:1,h2:1:8:8,h1:100:16:1,h2:100:8:8
python3 memory.py php-memory.jsonl nginx-php,apache-php sites:1,idle:h1:1000,idle:h2:1000
```

- At full load, look at `core_busy`. Below 95, PHP was the limit and not the web server. `core_us` at the fixed rate is the fair comparison.
- PHP-FPM is a service of its own, so its memory is not in the numbers.
- Pitu joins when it speaks to PHP-FPM ([issue 39](https://github.com/sokmo-io/pitu/issues/39)). Until then its row would be another application, so there is none.
- Still open: a Laravel page in place of `index.php`, connections to PHP-FPM that stay open, and static files beside PHP.

The [results](../docs/research/engine-prototypes.md#https-against-nginx-and-apache) of 23 December 2026 have their raw output in [`results/2026-12-23-https`](results/2026-12-23-https). The [second round](../docs/research/engine-prototypes.md#quiet-connections-give-their-memory-back) of that day is in [`results/2026-12-23-quiet`](results/2026-12-23-quiet), the [third](../docs/research/engine-prototypes.md#a-minute-after-large-answers) in [`results/2026-12-23-memory`](results/2026-12-23-memory), and the [common run](../docs/research/engine-prototypes.md#four-servers-in-one-run) with Caddy in [`results/2026-12-29-common`](results/2026-12-29-common), with a first one in [`results/2026-12-23-common`](results/2026-12-23-common).
