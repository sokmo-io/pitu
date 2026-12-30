//! TLS clients that break the rules with the right keys.
//!
//! The generator is seeded, so a failure repeats on every machine.

#[path = "invariants/records.rs"]
mod invariants;

use invariants::{Outcome, check_handshake, check_records, finished, handshake};

/// The steps that `check_records` reads.
const TEXT: u8 = 0;
const LONG: u8 = 2;
const SEAL: u8 = 3;
const MESSAGE: u8 = 4;
const KEYS: u8 = 5;
const ALERT: u8 = 6;
const RAW: u8 = 7;
const CHANGED: u8 = 8;
const READ: u8 = 9;
const WRITE: u8 = 11;
const PART: u8 = 13;
const ROOM: u8 = 14;
const OTHER: u8 = 15;

/// `SplitMix64`.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        usize::try_from((value ^ (value >> 31)) >> 33).unwrap() % limit
    }

    fn byte(&mut self) -> u8 {
        u8::try_from(self.below(256)).unwrap()
    }
}

fn both(steps: &[&[u8]], expected: Outcome) {
    for version in [0, 1] {
        let input = [&[version], &steps.concat()[..]].concat();
        assert_eq!(check_records(&input), expected, "{version} {steps:?}");
    }
}

#[test]
fn a_client_that_keeps_the_rules_is_served() {
    use Outcome::Served;
    both(&[&[TEXT, 2, 1, 2], &[READ, 1], &[WRITE, 0, 0, 9]], Served);
    // The largest record, in parts of 700 bytes, and an answer of four records.
    both(&[&[PART, 2, 188], &[LONG, 1, 0x40, 0], &[READ, 9]], Served);
    both(
        &[
            &[ROOM, 0, 50],
            &[WRITE, 0, 0x7f, 0],
            &[WRITE, 1, 1, 1, 0, 0],
        ],
        Served,
    );
    // New keys, twice, and Pitu has to answer with its own.
    let keys = [&[KEYS, 1][..], &[TEXT, 1, 1], &[READ, 1], &[WRITE, 0, 0, 1]].concat();
    assert_eq!(check_records(&[&[0], &keys[..], &keys].concat()), Served);
    // Text with padding, which only TLS 1.3 has. Found by fuzzing.
    let padded = [SEAL, 0, 5, 1, 2, 23, 0, 0, READ, 1];
    assert_eq!(check_records(&[&[0], &padded[..]].concat()), Served);
    assert_eq!(
        check_records(&[&[1], &padded[..]].concat()),
        Outcome::Refused
    );
}

/// Pitu answers while half a message waits. rustls panics when it gets less than
/// the time before.
#[test]
fn half_a_message_does_no_harm() {
    let (half, rest) = ([MESSAGE, 3, 24, 0, 0], [MESSAGE, 2, 1, 0]);
    let answer = [&[READ, 1][..], &[WRITE, 0, 0, 9], &[OTHER, 2]].concat();
    both(&[&half, &answer], Outcome::Other);
    let input = [&[0][..], &[TEXT, 1, 1], &half, &answer, &rest, &answer].concat();
    assert_eq!(check_records(&input), Outcome::Other);
    // Another record in the middle of it, alone and with a broken one behind.
    let garbage = [RAW, 5, 23, 3, 3, 0, 40];
    for second in [&[TEXT, 1, 1][..], &garbage] {
        let input = [&half, &answer[..], second, &[RAW, 40], &[0; 40], &answer];
        both(&input, Outcome::Refused);
    }
}

#[test]
fn a_client_that_breaks_the_rules_is_refused() {
    use Outcome::Refused;
    let after = [&[TEXT, 1, 1][..], &[READ, 1], &[WRITE, 0, 0, 9]].concat();
    for wrong in [
        // One bit of a record, a record that is too long, and text without keys.
        &[CHANGED, 3, 1, 2, 3, 0, 9, 1][..],
        &[LONG, 1, 0x40, 1],
        &[RAW, 5, b'G', b'E', b'T', b' ', b'/'],
        // A type that does not exist, and an alert that ends everything.
        &[SEAL, 99, 1, 0],
        &[ALERT, 2, 40],
    ] {
        both(&[wrong, &after], Refused);
    }
    // A goodbye, also as a fatal alert, which fuzzing found.
    for level in [1, 2] {
        both(&[&[ALERT, level, 0], &after], Outcome::Other);
    }
}

/// A new handshake on a connection of TLS 1.2 never starts. The first wish is declined,
/// and the second one ends the connection.
#[test]
fn a_connection_keeps_its_first_handshake() {
    let hello = [
        &[1, 0, 0, 41, 3, 3][..],
        &[7; 32],
        // No session, one cipher suite and no compression.
        &[0, 0, 2, 0xc0, 0x2f, 1, 0],
    ]
    .concat();
    let wish = [&[MESSAGE, u8::try_from(hello.len()).unwrap()], &hello[..]].concat();
    let text = [TEXT, 1, 1, READ, 1];
    let check = |steps: &[&[u8]]| check_records(&[&[1], &steps.concat()[..]].concat());
    assert_eq!(check(&[&text, &wish, &text]), Outcome::Other);
    assert_eq!(check(&[&text, &wish, &wish, &text]), Outcome::Refused);
}

/// Found by the generator. rustls asserts that no alert follows its goodbye.
#[test]
fn nothing_is_read_after_the_goodbye_of_pitu() {
    let wrong = [RAW, 5, b'G', b'E', b'T', b' ', b'/'];
    both(&[&[OTHER, 1], &wrong, &[READ, 1]], Outcome::Other);
}

#[test]
fn no_steps_of_a_client_break_an_invariant() {
    let mut random = Random(0x5eed);
    let mut seen = [0; 3];
    for _ in 0..4_000 {
        let mut input = vec![random.byte()];
        for _ in 0..random.below(12) {
            let step = random.byte() % 16;
            // Most steps say how many bytes follow.
            let size = random.below(9);
            input.extend([step, u8::try_from(size).unwrap()]);
            input.extend((0..size).map(|_| random.byte()));
        }
        seen[match check_records(&input) {
            Outcome::Served => 0,
            Outcome::Refused => 1,
            Outcome::Other => 2,
        }] += 1;
    }
    // Otherwise the generator no longer tests anything.
    assert!(seen.iter().all(|&count| count > 200), "{seen:?}");
}

/// Messages under the right keys, where most of them are out of place.
#[test]
fn sealed_messages_during_a_handshake() {
    let whole = finished();
    let sealed = |kind: u8, content: &[u8]| {
        [&[kind, u8::try_from(content.len()).unwrap()], content].concat()
    };
    let check = |records: &[Vec<u8>]| check_handshake(&[&[128], &records.concat()[..]].concat());
    assert!(check(&[sealed(22, &whole)]));
    assert!(check(&[sealed(22, &whole[..9]), sealed(22, &whole[9..])]));
    let mut wrong = whole.clone();
    wrong[20] ^= 1;
    for records in [
        vec![sealed(22, &wrong)],
        vec![sealed(23, b"too early"), sealed(22, &whole)],
        vec![sealed(22, &[24, 0, 0, 1, 1]), sealed(22, &whole)],
        // New messages behind a change of keys.
        vec![sealed(22, &[&whole[..], &[24, 0, 0, 1]].concat())],
        vec![sealed(21, &[2, 40])],
        vec![],
    ] {
        assert!(!check(&records), "{records:?}");
    }
}

#[test]
fn no_handshake_breaks_an_invariant() {
    let mut random = Random(0x5eed);
    let mut accepted = 0;
    for old in [false, true] {
        let whole = handshake(old);
        // Whole, byte by byte, and to a client that takes 100 bytes at a time.
        for first in [0, 1, 64] {
            assert!(check_handshake(&[&[first], &whole[..]].concat()));
        }
        for _ in 0..4_000 {
            let mut input = [&[random.byte() % 128], &whole[..]].concat();
            for _ in 0..random.below(3) {
                let at = random.below(input.len());
                match random.below(3) {
                    0 => input.truncate(at + 1),
                    1 => drop(input.remove(at)),
                    _ => input[at] = random.byte(),
                }
            }
            accepted += usize::from(check_handshake(&input));
        }
    }
    assert!((2_000..7_000).contains(&accepted), "{accepted} accepted");
}
