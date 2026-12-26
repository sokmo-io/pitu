# Plan, written before the measurement

Two changes for uploads, which came out of the [comparison with nginx](https://github.com/sokmo-io/pitu/issues/190):

- **A.** `pitu-http`, the client for the application, gathers up to 128 KiB of an upload that has arrived, in place of 32. Only 8 uploads of a core may do that at a time.
- **B.** The engine for visitors over HTTP/2 (`visitor_engine = "pitu-http"`) reads all that arrived, up to 64 KiB, before it works and writes. Before, it did both after each TLS record.

| Server | What it is |
| --- | --- |
| `pitu-w1base` | The program without the changes |
| `pitu-w1ab` | With both. Hyper serves the visitors, so only A matters |
| `pitu-w1base:pitu-http`, `pitu-w1a:pitu-http`, `pitu-w1b:pitu-http`, `pitu-w1ab:pitu-http` | With the own engine: neither, A, B and both |
| `nginx-memory` | nginx with `client_body_buffer_size 128k`, the fair opponent of the last comparison |

Uploads of 100 KB in the six cases of that comparison, 16 rounds of three seconds, every server started again before each run. Then answers of 1 KB and 100 KB with both engines, 8 rounds, to see that nothing else got slower. Before all that, every byte of answers and uploads with a reload each second.

- Each change is compared with the same engine without it. A number is the middle of the ratios of neighbouring runs, and the range holds the middle of 95% of random samples.
- A change is better or worse when the range does not contain 100. **A change that is better in no case for requests, processor time or p99 stays out.** So does one that is worse in a case and not worth it.
- Memory with 1,000 connections must not be higher.
- Over HTTP/1.1 B changes nothing, so `pitu-w1b:pitu-http` shows there how large chance is.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

## What was seen before

Trials of six rounds of two seconds chose the sizes. None of those numbers counts here.

- 128 KiB brought more than 64 over HTTP/1.1. With 64 uploads at a time in place of 8, memory with 1,000 connections was 10% higher and nothing was faster.
- The small writes to the visitor are `WINDOW_UPDATE` frames. To leave out those that the rest of an upload does not need, and to write all of them only at the end of a turn, brought nothing that could be measured. Both stayed out.

## The deciding run, planned after the first one and before its own numbers

The first run is in `first.txt`, and `second.sh` replaces it for uploads. Three things were wrong.

- **A needed more memory with 1,000 connections.** With hyper it was 102.9% (101.3–103.8) over HTTP/1.1, and this plan does not allow that. 8 uploads of each core held up to 96 KiB more. So A changed: an upload gathers 128 KiB only while at most 16 uploads run on its core. With 1,000 connections all of them behave as before.
- **The memory of some servers could not be compared.** Servers with the same program share its pages, about 2.3 MiB, and the kernel counts them for one of them only. `pitu-w1base` and `pitu-w1ab` ran with hyper too, which paid for them. `pitu-w1a:pitu-http` and `pitu-w1b:pitu-http` paid alone. Now no program runs twice at a time, so each engine has a part of its own.
- **One case was worse.** With both changes and the own engine, uploads over HTTP/1.1 without a length came to 95.0% (92.5–99.9) of the requests. B does nothing there, and A alone had 100.1%. If the range of A or of both lies under 100 again, the text says that A is worse there.

The rules stay the same, with `pitu-w2a` and `pitu-w2ab` for the new A. The program with B alone is the same as in the first run. The answers are not measured again, because A does nothing for a request without a body, and B did not change.

## A control run after the review

This part was written after its run. The review led to `pitu-w6ab`, the program that goes in. An upload that failed does not count as a running one any more, and one that is sent again does. A turn still ends its reads after 64 KiB, but the last read now has room for two TLS records and not for 64 KiB more, so a turn reads less than 96 KiB.

`control.txt` compares it with `pitu-w2ab`, the program of the deciding run: own engine, 24 rounds of three seconds, over HTTP/2 with 8 connections and 8 uploads of 100 KB on each. It has 99.0% of the requests (91.0–108.0). The run was noisy. No loss was measured, and one of a few percent is not ruled out. The program before both changes was not in this run, so every gain in the text is one of the deciding run.

Then `small.py` counted the small writes to the visitor for `pitu-w1base` and `pitu-w6ab`. It slows the server down, so its speeds are not a result.

Smaller bounds were tried too, 64 KiB and room for one record. They cut records in two, were slower and stayed out. Their rounds are not here.

## The final program in all six cases, planned before its run

The deciding run measured `pitu-w2ab`. The program that went in is `pitu-w6ab`, so the six cases are measured once more with it. `final.sh`: 16 rounds of three seconds, every server started again before each run, the order turned around in each round. First the own engine: `pitu-w1base:pitu-http`, `pitu-w6ab:pitu-http` and `nginx-memory`. Then hyper for visitors: `pitu-w1base`, `pitu-w6ab` and `nginx-memory`.

- The rules are those of the deciding run: the middle of the ratios of neighbouring runs, and better or worse only when the range does not contain 100. A run that the host disturbed is repeated and does not count.
- It runs once. Whatever comes out replaces the numbers of the deciding run in the text, also when it is less.
- Nothing is changed in the program after it.

### What came out

This part was written after the run. `final-own.txt` and `final-hyper.txt` have the rounds, and `judge.txt` compares them. The run gained less than the deciding one. With the own engine over HTTP/2 with 8 connections and 8 uploads on each, it has 105.8% of the requests (97.1–110.3) in place of 110.3%, so no gain is proven there any more. 21 runs were disturbed and do not count. No request failed.
