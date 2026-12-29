//! The normal form of a path and the rules that match it.
#![no_main]

#[path = "../../crates/pitu/tests/invariants/paths.rs"]
mod paths;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    paths::check_path(input);
});
