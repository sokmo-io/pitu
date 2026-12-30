# Choosing the next HTTP/2 stream, 31 December 2026 (#101)

## Before the change

For each attempt to send one frame in [outgoing.rs](../../../crates/pitu-http/src/http2/connection/outgoing.rs), the connection does up to two linear scans and one binary search.

1. `next_stream` checks every open stream with `can_send`. Filtering, making candidates and finding the minimum in `priority::choose` share one pass. With no candidate the batch stops here.
2. `Streams::find` searches the sorted list by stream ID to recover the winner’s index. This takes logarithmic time.
3. Before sending, `goes_on` checks whether the application may supply more than one frame. With priorities and a non-incremental winner the answer is yes without a scan. Otherwise it calls `can_send` again until the second ready stream or the end. With all streams ready it visits two entries (one for a single stream). With one ready out of 100 it visits all 100 again.

The batch can make another attempt if polling a body produces no frame. The connection also checks deadlines at the start of a turn, polls work each round and updates patience when a poll returns pending. Those checks are separate from choosing each frame.

## Result

Keep the change. At 32 and 100 ready streams every one-pass run took less time than the fastest old run, both with and without priorities. With mixed priorities and only one ready stream, the ranges overlap. The winner there is non-incremental, so the old code already skipped the second scan. The small difference in that case may be noise.

The table gives median nanoseconds per choice across ten runs of each version, with the full range in parentheses. The percentage compares the two medians. A negative change means less time. Each pair ran both versions, alternating which went first.

| Priorities | Ready/open | Before, ns | After, ns | Change | Faster pairs |
| --- | ---: | ---: | ---: | ---: | ---: |
| Turns | 1/1 | 2.55 (2.48–2.57) | 1.63 (1.62–1.63) | -36.1% | 10/10 |
| Turns | 8/8 | 20.95 (20.84–21.07) | 10.00 (9.87–10.24) | -52.2% | 10/10 |
| Turns | 32/32 | 70.86 (69.94–71.78) | 29.77 (29.55–30.11) | -58.0% | 10/10 |
| Turns | 100/100 | 196.60 (194.57–198.87) | 94.10 (87.35–95.87) | -52.1% | 10/10 |
| Turns | 1/100 | 148.84 (139.49–155.36) | 66.63 (65.63–75.61) | -55.2% | 10/10 |
| Mixed | 1/1 | 1.86 (1.85–1.88) | 1.62 (1.54–1.63) | -12.9% | 10/10 |
| Mixed | 8/8 | 16.53 (16.44–16.60) | 15.57 (14.51–15.97) | -5.8% | 10/10 |
| Mixed | 32/32 | 55.60 (55.43–56.11) | 50.56 (46.11–51.04) | -9.1% | 10/10 |
| Mixed | 100/100 | 171.30 (170.89–177.02) | 150.09 (127.80–153.62) | -12.4% | 10/10 |
| Mixed | 1/100 | 68.66 (67.46–76.61) | 66.68 (66.43–68.37) | -2.9% | 10/10 |

## What changed

The scan now keeps the index in the open list and counts ready answers. The count tells whether the winner is alone. With just one open stream a single readiness check suffices. The list stays in increasing stream ID order, so keeping the first equal candidate preserves the old tie-break. Without priorities and on every eighth turn the smallest last-served number wins. Otherwise the comparison uses urgency, then whether an answer is incremental, then the last turn for incremental answers. No window, deadline or frame accounting changed.

The [tests and measurement](../../../crates/pitu-http/src/http2/connection/outgoing/selection.rs) compare both the index and permission to supply more than one frame with the previous rule on 10,000 seeded states. A debug test with only the last stream ready counted 200 readiness checks before and 100 after. The counter is absent from the release build.

## How to repeat

One thread on macOS arm64, Rust 1.85.1, release with fat LTO and one code generation unit. Each run reports the median time per choice over 11 batches. Each batch makes `4,000,000 / open streams` choices. Each choice includes deciding how much work to ask for, incrementing the frame number and marking the winner served. Setup, polling the bodies, writing bytes and updating windows are outside the timing. These figures measure the scheduler in memory. They cannot predict throughput over a network.

All streams have a buffered body part. In the 1/100 case only the last stream has window space. “Turns” means no priority signal. “Mixed” enables priorities, with urgency `(5 * i + 3) % 8` and every third stream non-incremental, starting at zero. Both cases start with the same last-served number for every stream and advance the turn after every choice.

Build the unit test binary for each version and save the executables separately. For the earlier source, add `#[cfg(test)] mod selection;` to `outgoing.rs` and copy the linked test file through the end of `time_next_stream`. Replace the call returning a pair with `let index = current.next_stream().unwrap();` followed by `let goes_on = current.goes_on(index);`. Use the executable paths printed by the builds for `before` and `after`.

```sh
CARGO_INCREMENTAL=0 cargo +1.85 test --offline --locked -j 2 -p pitu-http --lib --release --no-run
for round in 1 2 3 4 5; do
    for binary in "$before" "$after" "$after" "$before"; do
        "$binary" time_next_stream --ignored --nocapture
    done
done
```

## Final runs in order, ns per choice

| Run | Version | Turns 1/1 | Turns 8/8 | Turns 32/32 | Turns 100/100 | Turns 1/100 | Mixed 1/1 | Mixed 8/8 | Mixed 32/32 | Mixed 100/100 | Mixed 1/100 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 2.57 | 21.01 | 70.92 | 198.87 | 139.49 | 1.88 | 16.44 | 55.43 | 173.78 | 76.61 |
| 2 | after | 1.62 | 10.00 | 29.84 | 93.88 | 65.63 | 1.62 | 14.51 | 50.63 | 150.15 | 66.43 |
| 3 | after | 1.62 | 10.06 | 29.62 | 94.95 | 66.02 | 1.63 | 15.58 | 51.03 | 151.77 | 68.37 |
| 4 | before | 2.55 | 20.93 | 70.97 | 196.75 | 155.36 | 1.86 | 16.55 | 55.46 | 171.70 | 76.37 |
| 5 | before | 2.55 | 20.94 | 70.70 | 194.57 | 150.55 | 1.85 | 16.53 | 55.70 | 171.21 | 68.24 |
| 6 | after | 1.63 | 10.24 | 30.07 | 87.35 | 66.75 | 1.62 | 14.85 | 46.11 | 127.80 | 66.93 |
| 7 | after | 1.62 | 10.01 | 29.78 | 89.63 | 75.25 | 1.62 | 15.47 | 50.50 | 144.01 | 66.50 |
| 8 | before | 2.53 | 20.84 | 70.75 | 196.50 | 151.84 | 1.86 | 16.49 | 55.59 | 171.59 | 68.03 |
| 9 | before | 2.55 | 20.89 | 71.41 | 196.19 | 148.99 | 1.86 | 16.51 | 55.64 | 171.01 | 72.42 |
| 10 | after | 1.63 | 9.98 | 30.06 | 87.60 | 66.51 | 1.55 | 15.81 | 50.19 | 149.17 | 67.04 |
| 11 | after | 1.62 | 9.91 | 29.68 | 95.87 | 66.47 | 1.63 | 14.71 | 50.35 | 150.18 | 66.43 |
| 12 | before | 2.54 | 21.00 | 70.34 | 195.27 | 140.57 | 1.86 | 16.53 | 55.43 | 171.38 | 69.39 |
| 13 | before | 2.55 | 20.91 | 71.01 | 196.70 | 148.81 | 1.86 | 16.52 | 55.61 | 171.03 | 67.46 |
| 14 | after | 1.63 | 9.98 | 29.64 | 94.32 | 66.02 | 1.63 | 15.75 | 51.04 | 150.61 | 66.44 |
| 15 | after | 1.63 | 10.05 | 29.75 | 94.83 | 75.41 | 1.62 | 15.56 | 50.85 | 150.03 | 66.43 |
| 16 | before | 2.54 | 20.96 | 70.80 | 197.59 | 148.88 | 1.86 | 16.54 | 55.61 | 170.89 | 69.07 |
| 17 | before | 2.48 | 21.07 | 69.94 | 197.63 | 142.07 | 1.86 | 16.54 | 55.56 | 171.14 | 67.54 |
| 18 | after | 1.63 | 10.18 | 29.55 | 95.54 | 75.51 | 1.54 | 15.74 | 50.71 | 153.62 | 66.87 |
| 19 | after | 1.63 | 9.87 | 30.11 | 87.68 | 75.61 | 1.60 | 15.97 | 49.89 | 130.64 | 66.86 |
| 20 | before | 2.56 | 20.95 | 71.78 | 195.00 | 145.81 | 1.86 | 16.60 | 56.11 | 177.02 | 67.53 |

## Earlier measurements, ns per choice

These runs are separate from the final comparison. First, five runs on the original code before changing selection.

| Run | Version | Turns 1/1 | Turns 8/8 | Turns 32/32 | Turns 100/100 | Turns 1/100 | Mixed 1/1 | Mixed 8/8 | Mixed 32/32 | Mixed 100/100 | Mixed 1/100 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 2.54 | 21.05 | 70.86 | 196.57 | 140.70 | 1.87 | 16.52 | 55.83 | 171.97 | 68.58 |
| 2 | before | 2.53 | 21.08 | 70.98 | 196.52 | 146.54 | 1.86 | 16.54 | 55.75 | 171.06 | 67.59 |
| 3 | before | 2.53 | 20.89 | 71.76 | 193.65 | 140.20 | 1.87 | 16.55 | 57.05 | 178.60 | 77.48 |
| 4 | before | 2.60 | 21.22 | 71.64 | 196.54 | 143.08 | 1.87 | 16.52 | 56.16 | 174.80 | 82.60 |
| 5 | before | 2.58 | 20.85 | 69.53 | 196.03 | 141.38 | 1.87 | 16.49 | 56.28 | 175.51 | 77.93 |

The first version kept the index and counted ready answers. It used `min_by_key` on the priority tuple. With mixed priorities it was slower, as it was for a single open stream.

| Run | Version | Turns 1/1 | Turns 8/8 | Turns 32/32 | Turns 100/100 | Turns 1/100 | Mixed 1/1 | Mixed 8/8 | Mixed 32/32 | Mixed 100/100 | Mixed 1/100 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 2.57 | 21.27 | 71.02 | 197.87 | 147.34 | 1.88 | 16.60 | 56.19 | 173.66 | 67.97 |
| 2 | after | 4.48 | 10.49 | 30.09 | 93.03 | 75.80 | 4.01 | 23.79 | 84.56 | 247.03 | 72.93 |
| 3 | after | 4.53 | 10.82 | 30.14 | 95.12 | 66.96 | 4.01 | 23.71 | 84.77 | 255.20 | 68.37 |
| 4 | before | 2.57 | 21.07 | 71.89 | 199.35 | 148.57 | 1.88 | 16.64 | 56.37 | 174.63 | 69.15 |
| 5 | before | 2.58 | 20.93 | 71.85 | 199.56 | 147.86 | 1.87 | 16.70 | 56.56 | 175.75 | 77.26 |
| 6 | after | 4.58 | 10.55 | 30.29 | 94.79 | 66.89 | 3.98 | 24.08 | 88.03 | 265.11 | 75.86 |
| 7 | after | 4.55 | 10.54 | 30.25 | 95.00 | 67.29 | 4.00 | 23.82 | 85.54 | 253.79 | 67.62 |
| 8 | before | 2.51 | 21.14 | 71.94 | 197.98 | 149.04 | 1.87 | 16.83 | 56.56 | 173.92 | 69.24 |
| 9 | before | 2.57 | 21.01 | 70.72 | 198.65 | 150.27 | 1.87 | 16.67 | 55.97 | 172.86 | 71.18 |
| 10 | after | 4.48 | 10.47 | 30.73 | 95.82 | 76.47 | 4.03 | 23.86 | 87.66 | 247.31 | 75.64 |
| 11 | after | 4.52 | 10.59 | 30.71 | 95.42 | 66.97 | 3.97 | 24.00 | 85.38 | 248.57 | 67.52 |
| 12 | before | 2.48 | 20.96 | 71.36 | 197.96 | 143.14 | 1.87 | 16.77 | 56.10 | 173.96 | 76.98 |

Three individual trials followed, in order. The first combined urgency and the incremental flag into one number. The second compared the tuples directly and kept the first on ties. The third also handled a single open stream directly. The final paired runs above use the third approach after rebuilding with the expanded randomized test.

| Run | Version | Turns 1/1 | Turns 8/8 | Turns 32/32 | Turns 100/100 | Turns 1/100 | Mixed 1/1 | Mixed 8/8 | Mixed 32/32 | Mixed 100/100 | Mixed 1/100 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | after | 4.01 | 10.33 | 30.26 | 87.76 | 74.12 | 3.46 | 15.70 | 54.70 | 170.81 | 70.91 |
| 2 | after | 4.14 | 11.00 | 29.68 | 87.91 | 67.54 | 3.45 | 13.03 | 38.81 | 130.29 | 65.71 |
| 3 | after | 1.66 | 10.34 | 31.80 | 99.29 | 76.25 | 1.66 | 13.12 | 43.14 | 128.61 | 67.50 |
