# Plan, written before the measurement

One program, `application_client = "hyper"` against `"pitu-http"`. The rule is the one of [RFC 0003](../../../docs/rfcs/0003-pitu-http.md#when-a-part-is-kept). How it is read:

- The case that the client was made for: HTTP/2, 1 KB, 1,000 connections with one request each.
- A number is the middle of the ratios of neighbouring runs, pitu-http to hyper. The range holds the middle of 95% of random samples.
- Slower: a ratio of requests per second below 97%. Larger: a ratio of memory above 105%. The range does not excuse either.
- p99 higher: a ratio above 100% with a range that does not contain 100%. It is read at full load and at a fixed rate.
- 100 KB over HTTP/2: a ratio of requests per second below 100% with a range that does not contain 100% is slower.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

`full.sh` has the cases, the rounds and the order.
