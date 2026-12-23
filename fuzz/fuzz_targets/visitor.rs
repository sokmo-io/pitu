//! Any requests on a connection are refused or read in the one way that their bytes
//! allow, wherever they are cut.
#![no_main]

#[allow(dead_code, reason = "the tests use more of it")]
#[path = "../../crates/pitu-http/tests/visitor/invariants.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check(input);
});
