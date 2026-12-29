//! Each line is a separate Accept-Encoding field.
#![no_main]

#[path = "../../crates/pitu/tests/invariants/encoding.rs"]
mod encoding;

libfuzzer_sys::fuzz_target!(|input: &[u8]| encoding::check(input));
