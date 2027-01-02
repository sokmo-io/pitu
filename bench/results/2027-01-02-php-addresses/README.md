# FastCGI address parameters (#377)

2 January 2027, macOS on ARM64, Rust 1.100.1, test profile. After ten calls to
[`params`](../../../crates/pitu/src/server/php.rs), count allocations in the next call.
Growing a string counts again. The [request](../../../crates/pitu/src/server/php/addresses.rs)
was a direct GET without headers or a body, with `/public` as its folder.

| Server and visitor | Before | With one stack buffer |
| --- | ---: | ---: |
| `192.0.2.1` and `198.51.100.2` | 8 | 4 |
| The same pair mapped to IPv6 | 8 | 4 |
| `2001:db8::1` and `2001:db8::2` | 8 | 4 |
| Two IPv6 addresses of 39 characters each | 12 | 4 |

Formatting the two addresses as strings alone took 4 allocations in the first three
cases and 8 in the last. The four allocations left are for the FastCGI records,
the program path and the two ports. This run measures only the parameters.
