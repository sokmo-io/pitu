# Compressors: memory, size and time

29 December 2026. A small program for the choice in [RFC 0012](../../../docs/rfcs/0012-compression.md). It is not a benchmark of Pitu, which does not compress yet.

- **[main.rs](main.rs)** gives each compressor the same files in parts of 16 KiB. It counts the memory that one compressor holds after the largest file. For gzip that is every allocation, for zstd what the library says about itself.
- **[packages.toml](packages.toml)** is its `Cargo.toml`. Used: `flate2` 1.2.0 with `zlib-rs` 0.6.10, and `zstd-safe` 7.4.2 with zstd 1.6.0.
- **[result.txt](result.txt)** has a row for each compressor: KiB for one, then the bytes that come out and the best time of seven rounds for each file.

The files were a changelog in JSON, a page of sokmo.io, and two scripts and the styles of the Sokmo panel. They are not kept here. Put your own files with these names into a folder `data` to repeat it.

**The times are from one thread of a Mac that did other work too.** They show which compressor takes more time, and nothing about a server.
