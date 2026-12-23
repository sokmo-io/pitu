# Plan, written before the measurement

The same program with `application_client = "hyper"` and `"pitu-http"`, after the second change for uploads, and nginx beside the two. The rule is read as in the [plan before](../2026-12-23-pitu-http/plan.md), pitu-http against hyper. nginx is there to compare and decides nothing.

1. `first`: uploads over HTTP/1.1 and HTTP/2, and the main case.
2. Only if the upload over HTTP/1.1 keeps the rule (at least 97% of the requests, no higher p99): `duel` with all 16 cases, and three passes of the memory.

**Changed after the first case of `first` was in, before `duel` started.** The code got a small change that clippy asked for, which does the same. So `duel` measures all 16 cases with that final program (`pitu-a71c`) and not only the other 13. To stay within two hours it has 10 rounds, and nginx runs only in the 12 cases at full load.

**Added after `duel` was in, before `more` started.** 1 KB over HTTP/1.1 with 16 connections has 96.4% (93.0–102.5) in `duel`, below the limit of 97%. That result stands. `more` measures this one case once with 40 rounds, to see how much of it is chance. It is reported beside the 96.4% and does not replace it.
