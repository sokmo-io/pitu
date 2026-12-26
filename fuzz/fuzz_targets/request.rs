//! Any request is refused or reaches the one site it names, and only a trusted proxy can say
//! who the visitor is.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu/tests/invariants/mod.rs"]
mod invariants;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    invariants::check_request(input);
    invariants::check_visitor(input);
});
