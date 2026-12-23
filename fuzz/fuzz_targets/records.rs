//! No client that finished its handshake breaks the TLS records of Pitu.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu/tests/invariants/records.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_records(input);
});
