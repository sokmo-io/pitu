# Plan, written before the measurement

**The question:** may `visitor_engine = "pitu-http"` replace `"hyper"` as the default for visitors, over HTTP/1.1 and HTTP/2? This is step 4 of [issue 102](https://github.com/sokmo-io/pitu/issues/102), with the points of [issue 213](https://github.com/sokmo-io/pitu/issues/213). The rule is that of [RFC 0003](../../../docs/rfcs/0003-pitu-http.md#when-a-part-is-kept). No limit is softer here. Where the RFC leaves a choice, this plan makes it and says so.

**Status: a draft.** It counts from the commit that fills in this table. After that commit nothing changes in this folder except by a note with a date and a reason.

| To fill in before the start | |
| --- | --- |
| Commit of Pitu, SHA-256 of the program | `291ffe5`, `d6afdc5391885c47160c7d48809db30f420bb7cc3f9c92a29712788699bace5d` |
| Commit of the bench scripts, version of nginx | `291ffe5` for `bench/https` and `bench/servers`, this folder as it was merged. nginx 1.30.9. SHA-256 of `https-load`: `ca50c8090b750eaf7d06465489adcbb72ab8ae08d9e25fe3578774a72022a845` |
| Step 3 of issue 102 (slow uploads over few HTTP/2 connections) | Finished in [#364](https://github.com/sokmo-io/pitu/pull/364) |
| What the trial showed | On 1 January 2027, one round of every step on both servers with two processors: 41 of 41 steps ended well, no request failed, and `judge.py` could read every case. It took 84 minutes on 24.04 and 75 on 26.04. The host disturbed 23 of 116 runs on 24.04 and 10 of 103 on 26.04, and these were run again, so the whole run can take longer than `full.sh` says. The small server had no trial of this script. Its cases ran there before, for issue 365 |

## The programs

| Name | What it is |
| --- | --- |
| hyper | Pitu with `visitor_engine = "hyper"` |
| pitu-http | **The same file**, with `visitor_engine = "pitu-http"` |
| nginx | From nginx.org, the same version on every server. **It decides nothing.** |

`application_client` keeps its default on both sides. For uploads of 100 KB nginx keeps them in memory (`nginx-memory`), and beside other requests or over a slow line it passes them on (`nginx-stream`). One setting for each case is not enough to claim a lead over nginx with uploads.

## The machines

| Folder | Machine | What it can show | What it cannot |
| --- | --- | --- | --- |
| `ubuntu-24.04`, `ubuntu-26.04` | 2 shared processors, 4 GB. The web server has one, the application and the load share the other | The cost of the engine, because the web server is the part that is busy | A real network, and Pitu on more than one processor |
| `small` | 1 shared processor, 1 GB, Ubuntu 24.04. **The load comes from a second machine** in the same private network: the 24.04 server, after its own run | What a small server carries when Pitu and the application share its processor, and whether the memory is enough | The cost of the engine alone. The application takes a part of the time, so a difference in requests looks smaller than it is |

The load cannot run on the small server. The load tool refuses a machine with one processor, and it would take time from the server and measure itself. If the private network is full before the processor (`busy` below 95%), the requests there show the network. The notes then say so, and memory and p99 still count.

## The cases

A cell is the protocol, the KB of an answer, the connections, the requests at once on each, and a rate if there is one.

**Full load:** 40 rounds of 3 seconds.

| Cell | Why it is here |
| --- | --- |
| **`h2:1:1000:1`** | **The main case for HTTP/2.** RFC 0003 used it for part 1, and RFC 0005 has its goal there |
| **`h1:1:1000:1`** | **The main case for HTTP/1.1**, as in the run of 24 December 2026 |
| `h2:1:8:8`, `h1:1:16:1` | Small answers, few connections: the plain cost of a request |
| `h2:1:8:50` | Many streams on a connection. The choice of the next stream looks at all of them |
| `h2:100:8:8`, `h1:100:16:1` | Large answers, few connections. Over HTTP/1.1 the speed was Not decidable before |
| `h2:100:1000:1`, `h1:100:1000:1` | Large answers, many visitors: the reason for issue 213. Its p99 went from 270 to 1,360 ms over HTTP/2 |
| `h2:1up100:8:8`, `h1:1up100:16:1` | Uploads with a length. Over HTTP/2 this is the known weak case |
| `h2:1chunk100:8:8`, `h1:1chunk100:16:1` | Uploads without a length, which take another way through the code |
| `h2:1up100:1000:1` | Many uploads at once, where the windows cost memory |

**Fixed rate:** 120 rounds of 5 seconds: 40 with nginx, and 80 more at the end of the run without it. Here p99 is the waiting time of a server that is not full: `h2:1:1000:1:4000`, `h2:100:8:8:1000`, `h2:1up100:8:8:1500`, `h1:1:16:1:5000`, `h1:100:16:1:1000`.

**The others:**

| Case | Rounds | Why it is here |
| --- | --- | --- |
| `h2:1:8:8:1000` beside `h2:1up1000:4:2:200` | 120 of 5 s, in the same two parts | Small requests while others upload 1,000 KB, 200 times a second. Both loads are judged |
| `h2:100:8:4@40:100`, `h2:1up100:8:4@40:100` | 20 of 15 s | A slow line: 40 ms there and back, 100 Mbit/s for all. The line is full, so p99 and memory are what can differ |
| `h2:1up100:64:8@20:10000` | 40 of 15 s | A far line that is not full: 20 ms there and back, and 512 uploads at once. The windows of HTTP/2 and the receive buffer of Linux decide how long an upload waits. 12 rounds before this plan left a wide range for p99, so it has more rounds |
| Reload: `h1:1:100:1:2000`, `h2:1:10:10:2000` | 20 of 20 s | Ten reloads under load. **Failed requests, closed connections and requests per second decide. p99 is shown and decides nothing**, see below. Runs without a reload stand beside them and decide nothing either |
| Memory at full load: the five cells with 1,000 connections | 6 | Until it no longer grows, 60 seconds or 180 |
| `slow:h2:200`, `slow:h1:200` | 6 | Visitors who take 4 KB of 1 MB each second |
| `idle:h2:1000`, `idle:h1:1000` | 6 | Quiet connections |
| `sites:400` | 6 | Many sites, each with a certificate |
| `small`: `h2:1:1000:1`, `h2:100:1000:1`, `h2:100:100:10`, `h1:100:1000:1` | 20 of 20 s | The cases that need the most memory, **with twice the usual limit of TCP**, see below |
| `small`: `h2:1:1000:1:1000` | 40 of 20 s | A rate that a small server has to carry, with the same limit |
| `small`, folder `usual`: the three cases of 100 KB | 12 of 20 s | The same with the limit that Linux chooses. **Shown first in the notes, and decides nothing** |

**One setting of Linux is changed, on the small server only, and for all servers alike.** With 1 GB, Linux gives all TCP connections together about 54 MiB (`net.ipv4.tcp_mem`). Before this plan, [12 rounds there](https://github.com/sokmo-io/pitu/issues/365#issuecomment-8273352906) showed what follows when 1,000 answers of 100 KB are open: pitu-http had 93% of hyper's requests with 1 stream on a connection and 74% with 10, and p99 was 123% and 156%. These would be four missed limits. With twice the limit, 6 rounds gave 110% and 101%, with p99 at 103% and 91%. So **this plan knows that pitu-http loses there without the setting**, and it judges the server with the setting. That is fair only if people get it: the guide names it and `pitu --check --server` asks for it before the default changes. Both have to be in the release that changes the default.

**The other settings of Linux stay as Ubuntu has them.** Over a line with a delay, the receive buffer that a connection starts with counts for more than the engine: with 1 MiB in place of 128 KiB, p99 of uploads fell to about half [with both engines on one server](https://github.com/sokmo-io/pitu/issues/213#issuecomment-8250813855). Nobody has to change it to use Pitu, so the run does not either. `machine.txt` has the values of each server.

Before all of them, `check.py` compares every byte of answers and uploads with a reload each second.

### Left out, and why

- **1 MB answers, and an application that closes each time:** met every limit on 24 December 2026, and the way through the engine is that of 100 KB and 1 KB.
- **`h1:1up100:1000:1`:** 38% faster with 73% less memory on that day. The same case is here over HTTP/2.
- **Uploads at a fixed rate over HTTP/1.1:** met then. The full load of uploads is here.
- **HTTP without TLS, WebSockets, PHP, compression, other web servers:** they do not depend on the engine, or were not a question.
- **A new connection:** mostly the TLS handshake, which is the same code. An earlier run showed no difference.
- **Slow visitors and quiet connections on the small server:** the two larger ones show their memory.

## Order and rounds

- Neighbours are compared: A B C, then C B A. Every server starts again before each run. The cells over a line with a delay use `run.py`, which moves the first server on by one in each round.
- Memory and reloads turn around in each round. nginx has 3 rounds of memory in place of 6, to save time.
- **A run is disturbed** when the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated at once, up to four times (three for memory, reloads and the lines with a delay), and stays in the file with a mark. **At a fixed rate the rule is stricter: 1% for both processors together,** also for the two loads at once and for the reloads. A server that is not full answers in a millisecond, so a short break by the host is the whole p99. Nothing else makes a run disturbed, and no number is a reason. The rule is the same for both engines. Quiet and slow cases and 400 sites have no such check.
- **A stop** (somebody stops the service, or the machine restarts): the same command goes on. The step that was cut off starts again from its beginning. Its rows stay beside the new ones and do not count, and `stops.txt` lists it. The reason goes into the notes. Nobody looks at the results before the end.
- **A step that fails** is not run again. It has no result.
- **No case is measured again,** whatever its number is.
- The time: about 15 hours on each larger server, both at once, and then about 3.5 hours for the small one. [`full.sh`](full.sh) shows the sum. It comes from the times of the trial.

## The limits

A number is the median of the ratios of `pitu-http` to hyper, paired by case and round, with its 95% range from 2,000 samples and a seed of 1. [`judge.py`](judge.py) applies all of this, and [`test_judge.py`](test_judge.py) tests it.

| Limit | Met | Not decidable | Missed |
| --- | --- | --- | --- |
| Main case, each of the two: 10% more requests **or** 20% less memory | One of them with its whole range | Only with its median | Neither |
| Requests per second, every case | Whole range at or above 97% | Median at or above 97%, range reaches below | Median below 97% |
| Memory, every case | Whole range at or below 105% | Median at or below 105%, range reaches above | Median above 105% |
| p99, every case with a load except the reloads | Whole range at or below 105% | Median at or below 105%, range reaches above | Median above 105% |
| Failed requests, and connections that closed or did not open, each by itself | None | Some, and not more than with hyper | More than with hyper |
| Every byte (`check.py`) | All right | | One wrong, or it did not finish |

**A run that answered no request** does not count, however little memory it needed.

**No result** when a round is there twice, fewer than three quarters of the planned pairs are left, a step failed, a server is missing, or its memory still grew after 180 seconds in too many rounds.

### Choices that RFC 0003 leaves open

1. **Two main cases.** The setting is one for both protocols, so each has to show its gain.
2. **Each server is judged alone, and the worst word counts.** One number for all servers could hide a loss on one of them.
3. **Memory is judged twice.** The highest value of the processes, as in every run before, and the highest sum of processes and sockets. On a server with 1 GB the memory of the kernel is gone too. The second is an extra limit and never makes up for the first. This is for the longer runs of memory and the small server. The short runs read the memory of the processes once, at their end, and only that is judged there. The highest value of the sockets alone, and those of the application, are shown.
4. **Which memory counts.** Where the longer runs of memory have the same cell, only they count. The short runs give the memory of all other cells.
5. **Not decidable does not stop the change, unless the range is too wide:** requests below 94%, or p99 or memory above 110%. That is twice the limit. Such a run knows too little.
6. **Failed requests** have no limit in the RFC. This one is new.

## What follows

| What the run shows | What happens |
| --- | --- |
| Nothing missed, every result there, no range too wide | **The default may change.** Every Not decidable is listed by name. The review by somebody outside the project is a separate condition, and `"hyper"` stays as the way back for two releases |
| **One limit missed, in any case on any server** | **hyper stays.** The case becomes an issue. The next change of `pitu-http` that can make a request faster or slower brings the next full run, with a new plan |
| Only cases over HTTP/2 missed, or only over HTTP/1.1 | hyper stays for both. An engine for each protocol would need a setting that does not exist. It is a new decision, and this run may be a reason for it but not its proof |
| Only the small server missed | hyper stays. Small servers are what Pitu is for |
| The small server loses with the usual limit of TCP | Known before the run, see above. The notes and the guide say it with its numbers |
| Only the sum with the sockets missed | hyper stays. The next work is the limit for unsent bytes (points 2 and 3 of issue 213) |
| Nothing missed, but a result is missing or a range is too wide | **Not decided, hyper stays.** Another run needs a new plan with more rounds, for all cases and not only for this one |
| nginx is better somewhere | No effect on the default. The notes say it first |

All numbers are published, with the losses, whatever the outcome is. "Less memory than nginx" is claimed only for cases where every round agrees, with and without the sockets named.

**Why 120 rounds at a fixed rate.** Before this plan, 12 rounds of each case showed how far p99 goes up and down by itself. With 40 rounds, some cases would have ended with a range that is too wide in more than half of all runs, whatever the engines do. More rounds and the stricter rule are the answer to that, and the limits stay where they were.

**Why p99 beside a reload does not decide.** RFC 0003 has no case with a reload; this plan adds it, to see that no visitor loses a request or a connection. Before the plan, 40 rounds of `h2:1:10:10:2000` showed that p99 there is that of the host: on the 24.04 server it was 0.6 ms in some runs and 2 to 4 ms in others, with both engines, and it went up with the time that the host took, even below the strict 1%. The ratio was 96%, with a range from 73% to 176%. A limit of 5% on that would be a coin. The numbers are published all the same, and p99 without a reload has its limit in all other cases.

**Many limits, some chance.** About 280 words are given, and one missed is enough. A case that is truly equal has its median near 100, so chance alone rarely takes it past 3% or 5%. It can happen in noisy cases, p99 above all. That is accepted: a wrong "hyper stays" costs time, and a wrong change costs visitors.

## Before the start

1. Step 3 of issue 102 is finished and in the commit.
2. `./full.sh pitu-<name> trial` on both servers: one round of everything, to find mistakes in the scripts. It needs about 75 minutes. Its numbers never count, and the table above says what was seen.
3. The advice about the limit of TCP is in `pitu --check --server` and in the guide.
4. The table is filled in and committed.

## What stays unknown

- Real networks: lost packets, short queues, a slow line for each visitor, phones that change their network.
- Small requests and large uploads **on one connection**. The load tool has one kind of request for each connection, so the case here has them on different ones.
- Real browsers with their own order of requests, and more than one processor for Pitu.
- Attacks. Tests and fuzzing cover them, and no speed run does.
- Weeks of work: whether memory grows over days.
- Other providers and processors. The servers are shared, on one or two days.
- The peak of the sockets between two looks, one second apart.
