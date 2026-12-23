//! Any header blocks give the same headers as a plain reading, or are refused.

#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu-http/tests/http2/invariants.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_hpack(input);
});
