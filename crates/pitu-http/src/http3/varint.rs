//! Whole numbers in one to eight bytes. See RFC 9000, section 16.

/// The largest number, 2^62 - 1.
pub const MOST: u64 = (1 << 62) - 1;
/// The most bytes of one number.
pub const LONGEST: usize = 8;

/// The number at the start of `bytes`, and how many bytes it has. `None` means that
/// its end is missing.
///
/// A number may take more bytes than it needs.
pub fn read(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let length = 1 << (first >> 6);
    let rest = bytes.get(1..length)?;
    let start = u64::from(first & 0x3f);
    let number = rest
        .iter()
        .fold(start, |number, &byte| number << 8 | u64::from(byte));
    Some((number, length))
}

/// Add a number in as few bytes as possible. Everything above [`MOST`] is written as
/// [`MOST`].
pub fn write(number: u64, out: &mut Vec<u8>) {
    let (length, mark) = match number {
        0..=0x3f => (1, 0),
        0x40..=0x3fff => (2, 0x40),
        0x4000..=0x3fff_ffff => (4, 0x80),
        _ => (8, 0xc0),
    };
    let bytes = number.min(MOST).to_be_bytes();
    let start = out.len();
    out.extend_from_slice(&bytes[LONGEST - length..]);
    out[start] |= mark;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_examples_of_the_standard() {
        // RFC 9000, appendix A.1.
        for (bytes, number) in [
            (
                &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c][..],
                151_288_809_941_952_652,
            ),
            (&[0x9d, 0x7f, 0x3e, 0x7d], 494_878_333),
            (&[0x7b, 0xbd], 15_293),
            (&[0x25], 37),
            (&[0x40, 0x25], 37),
        ] {
            assert_eq!(read(bytes), Some((number, bytes.len())));
            for end in 0..bytes.len() {
                assert_eq!(read(&bytes[..end]), None);
            }
        }
    }

    #[test]
    fn a_number_takes_as_few_bytes_as_possible() {
        for (number, length) in [
            (0, 1),
            (63, 1),
            (64, 2),
            (16_383, 2),
            (16_384, 4),
            (1_073_741_823, 4),
            (1_073_741_824, 8),
            (MOST, 8),
        ] {
            let mut bytes = vec![7];
            write(number, &mut bytes);
            assert_eq!(bytes.len(), 1 + length, "{number}");
            assert_eq!(read(&bytes[1..]), Some((number, length)));
        }
    }
}
