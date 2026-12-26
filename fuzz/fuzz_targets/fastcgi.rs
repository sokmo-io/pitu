//! Whatever PHP-FPM sends, nobody takes a part of an answer for the whole.
#![no_main]

#[allow(dead_code, reason = "each target uses one of the shared checks")]
#[path = "../../crates/pitu-http/tests/fastcgi/checks.rs"]
mod checks;

libfuzzer_sys::fuzz_target!(|input: &[u8]| {
    checks::check_records(input);
    checks::check_exchange(input);
});
