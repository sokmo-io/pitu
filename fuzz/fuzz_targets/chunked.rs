//! Any chunked body is refused or ends at the same byte, however it is cut.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu-http/tests/client/invariants.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_chunked(input);
});
