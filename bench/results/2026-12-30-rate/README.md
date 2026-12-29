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
