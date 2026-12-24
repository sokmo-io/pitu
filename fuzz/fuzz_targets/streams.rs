//! Whatever a visitor does with a whole HTTP/2 connection, it keeps its limits and ends.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu-http/tests/http2/invariants.rs"]
mod invariants;
#[allow(dead_code, reason = "the tests use more of it")]
#[path = "../../crates/pitu-http/tests/http2/server.rs"]
mod server;
#[path = "../../crates/pitu-http/tests/http2/whole.rs"]
mod whole;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    whole::check(input);
});
