//! Any request stream is refused or has one reading, however it is cut.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu-http/tests/http3/invariants.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_request(input);
});
