# Allocations for one warm request

[Issue 40](https://github.com/sokmo-io/pitu/issues/40), Rust 1.85.1 on macOS arm64, test profile. Each cell gives allocations and total bytes allocated, including buffer growth. The test does not measure elapsed time.

| Case | Before | After |
| --- | ---: | ---: |
| Application GET | 6 / 733 | 6 / 733 |
| HTTP/1.1 small answer | 5 / 3,454 | 5 / 3,454 |
| HTTP/1.1 large answer | 5 / 2,430 | 5 / 2,430 |
| HTTP/1.1 large upload | 10 / 167,639 | 10 / 167,639 |
| HTTP/2 small answer | 23 / 6,408 | 23 / 6,408 |
| HTTP/2 large answer | 23 / 6,408 | 23 / 6,408 |
| HTTP/2 large upload | 40 / 107,073 | 40 / 107,073 |

The [visitor tests](../../../crates/pitu-http/tests/allocations.rs) end at a handler. The added application case starts with a prepared GET, boxes the exchange and polls through an empty 200 on a kept connection. The first run used the same case before adding `keep_head`. The second enabled it after the first exchange. No repeat occurred in either run.

The first write still drops the parsed head and extensions. The encoded head stays until the first answer byte or the decision to repeat. For this GET the buffer holds 43 bytes. Larger heads hold their own wire length.

```sh
CARGO_INCREMENTAL=0 cargo +1.85 test --offline --locked -j 2 -p pitu-http --test allocations -- --nocapture
```
