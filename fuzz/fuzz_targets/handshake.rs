//! No bytes during a TLS handshake make Pitu panic or wait for nothing.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu/tests/invariants/records.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_handshake(input);
});
