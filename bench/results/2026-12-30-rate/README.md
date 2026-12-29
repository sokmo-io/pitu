# Rate table storage, 30 December 2026

The [layout test](../../../crates/pitu/src/rate/clients.rs) passed on aarch64-apple-darwin with Rust 1.100.1. It measures the size of the type stored in each allocation, including padding.

| Part | Bytes |
| --- | ---: |
| One client and rule, including both links | 64 |
| Root pointer and entry count, once per table | 16 |

The table allocates one node per pair. The test excludes allocator metadata, synchronization, configuration and temporary request data. It does not measure resident memory.

```sh
CARGO_INCREMENTAL=0 cargo test --offline --locked -j 2 -p pitu --lib rate::clients::tests::bytes_per_client_including_both_links
```

## Sharing places between rules (#291)

On the same target and compiler, the rule data measured 64 bytes before and after. Each rule still has one pointer to that allocation per revision. The weak reference count is already in the allocation header, so counting places adds **0 bytes per live rule**. Each entry now holds a weak reference, with the room coming from the shorter representation of the refill deadline. The layout test still gives 64 bytes per node and 16 bytes per table for the root and length.

A retired rule with places outstanding now retains the allocation for its data and two reference counts (64 + 16 bytes here, excluding allocator overhead) until its last place expires. Its array of shared allowances is released with the last strong reference.

### Fixed clock

The [crowd tests](../../../crates/pitu/src/rate/tests/crowds.rs) use five requests an hour with no extra burst. Each crowd draws new /64s from one IPv6 /48. The probe at another site uses 1,000 distinct /64s in one /48, so all 1,000 would share a single allowance if the site got no places. A single IPv4 /24 has only 256 addresses.

| Crowds | Places used before | Places used after | Probe admitted before | Probe admitted after |
| --- | ---: | ---: | ---: | ---: |
| One | 65,536 | 49,152 | 5 | 1,000 |
| Two taking turns | 65,536 | 56,174 | 5 | 1,000 |
| Ten taking turns | 65,536 | 63,422 | 5 | 1,000 |
| One, then a reload adds the probe site | 65,536 | 49,152 | 5 | 1,000 |

Order matters. With successive crowds that each run until refused, the old table had no free places after the first crowd. The new table had 16,384, 4,096, 1,024, 256, 64, 16, 4, 1, 0 and 0 places free in turn. Once the table is full, the probe still gets five requests. A separate IPv4 test after two successive crowds admitted all four requests from each of 250 clients in one /24.

### Time around the decision

One thread made 20,000 requests at distinct /64s, first with an initially empty table, then with a table filled by other rules. Each measurement started in the clock callback just after the lock was taken and ended on return from the decision. This includes unlocking and any notification, excludes waiting for the lock, and cannot establish lock times under contention or on Linux. The clock advances in steps of about 42 ns here.

| Table | Version | Median in ns, three runs | 95th percentile in ns, three runs |
| --- | --- | --- | --- |
| Initially empty | Before | 42, 42, 42 | 84, 84, 84 |
| Initially empty | After | 42, 42, 42 | 83, 84, 83 |
| Full | Before | 125, 84, 125 | 208, 167, 167 |
| Full | After | 42, 42, 42 | 84, 84, 84 |

For each version, append the [timing test](places.rs) to `crates/pitu/src/rate/tests.rs` for the run. Before the change the rule data type was called `Rule`. To repeat on the version with the warning below, use `|_| {}` for the two warning callbacks and `table.lock().clients.len()` for the number of places. Run three times.

```sh
CARGO_INCREMENTAL=0 cargo test --offline --locked -j 2 --config 'profile.test.package.pitu.opt-level=2' -p pitu --lib rate::tests::measure_places -- --nocapture
```

### Full table warning (#21)

One thread called the [rate decision](../../../crates/pitu/src/rate.rs) in a [small loop](admissions.rs) on the same target and compiler as above. The first case repeats one address with a place. In the second, another rule holds the only place for the entire run, so every request uses a shared allowance. Both cases advance the request clock by 950 ns per call. The rate allows 1,000,000 requests per second.

| Allowance | Before, ns per request | After, ns per request |
| --- | ---: | ---: |
| Own place | 13.07 | 12.66 |
| Shared, table full | 25.23 | 24.96 |

Each run reports the median of 11 batches of 500,000 calls. The table gives the median of 20 runs for each version, alternating before, after, after, before ten times. The runs of one version differ more than the two versions do: the own place took 12.45 to 15.29 ns before and 11.92 to 14.04 ns after, the shared allowance 24.23 to 29.81 ns and 24.25 to 27.58 ns. This measures admission with an uncontended lock. It excludes routing, writing a warning and network traffic.

Append `admissions.rs` to `crates/pitu/src/rate/tests.rs` for the measurement. For the earlier version change the two warning callbacks from `|_|` to `||`. Save the two test binaries and run each with the same filter and `--nocapture` in the order above.

```sh
CARGO_INCREMENTAL=0 cargo test --offline --locked -j 2 --config 'profile.test.package.pitu.opt-level=2' -p pitu --lib rate::tests::time_admissions -- --nocapture
```
