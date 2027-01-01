//! The Huffman code for names and values. See RFC 7541, section 5.2 and appendix B.
//!
//! Codes of the same length are consecutive numbers, and a longer code is a larger
//! number once both start at the same bit. So the tables here follow from the list
//! of codes, and the compiler makes them.

#[allow(clippy::unreadable_literal, reason = "as the standard prints them")]
mod code;

use super::Error;
use code::CODE;

/// The symbol for the end, which is never sent as a whole.
const END: usize = 256;
/// Every character that is usual in a header has a code of at most ten bits.
const SHORT: u32 = 10;
/// The longest code.
const LONGEST: u32 = 30;

/// How many bytes `text` needs when it is packed.
pub fn length(text: &[u8]) -> usize {
    let bits: usize = text
        .iter()
        .map(|&byte| usize::from(LENGTHS[usize::from(byte)]))
        .sum();
    bits.div_ceil(8)
}

/// Pack a text.
pub fn write(output: &mut Vec<u8>, text: &[u8]) {
    // The lowest `count` bits wait for the rest of their byte.
    let (mut bits, mut count) = (0_u64, 0);
    for &byte in text {
        let (code, length) = CODE[usize::from(byte)];
        bits = bits << length | u64::from(code);
        count += u32::from(length);
        while count >= 8 {
            count -= 8;
            output.push((bits >> count & 0xff) as u8);
        }
    }
    if count > 0 {
        output.push((bits << (8 - count) & 0xff) as u8 | 0xff >> count);
    }
}

/// Unpack a text. It gets at most eight bytes for every five.
///
/// # Errors
///
/// [`Error::EndMark`] and [`Error::Padding`], with a part of the text in the output.
pub fn read(packed: &[u8], output: &mut Vec<u8>) -> Result<(), Error> {
    let mut rest = packed;
    // The next `count` bits, from the highest one.
    let (mut bits, mut count) = (0_u64, 0);
    // Far from the end, eight bytes at once. Then no code can be cut off.
    while let Some(next) = rest.first_chunk() {
        // The bits after `count` are read again the next time, and are the same.
        bits |= u64::from_be_bytes(*next) >> count;
        let whole = (63 - count) / 8;
        rest = &rest[whole as usize..];
        count += whole * 8;
        // The shortest code has five bits, so at most seven fit.
        let (mut text, mut size) = ([0; 8], 0);
        while count >= LONGEST {
            let (mut symbol, length) = SHORT_CODES[(bits >> (64 - SHORT)) as usize];
            let mut length = u32::from(length);
            if length == 0 {
                let (long, its_length) = long_symbol((bits >> 32) as u32);
                symbol = long.ok_or(Error::EndMark)?;
                length = its_length;
            }
            text[size & 7] = symbol;
            size += 1;
            bits <<= length;
            count -= length;
        }
        output.extend_from_slice(&text[..size]);
    }
    loop {
        while count <= 56 {
            let Some((&next, after)) = rest.split_first() else {
                break;
            };
            rest = after;
            bits |= u64::from(next) << (56 - count);
            count += 8;
        }
        // What is not there counts as ones, as the padding is.
        let window = (bits >> 32) as u32 | u32::MAX.checked_shr(count).unwrap_or(0);
        let (symbol, length) = first_symbol(window);
        if length > count {
            // Ones are the start of a long code, so nothing else can be left.
            let is_padding = count < 8 && window == u32::MAX;
            return if is_padding {
                Ok(())
            } else {
                Err(Error::Padding)
            };
        }
        output.push(symbol.ok_or(Error::EndMark)?);
        bits <<= length;
        count -= length;
    }
}

/// The symbol whose code these bits start with, and the length of the code. There is
/// always one. The end mark is `None`.
fn first_symbol(window: u32) -> (Option<u8>, u32) {
    let (symbol, length) = SHORT_CODES[(window >> (32 - SHORT)) as usize];
    if length > 0 {
        return (Some(symbol), u32::from(length));
    }
    long_symbol(window)
}

/// The same for a code of more than ten bits.
fn long_symbol(window: u32) -> (Option<u8>, u32) {
    let mut length = SHORT + 1;
    while length < LONGEST && window >= LONG_CODES[length as usize].end {
        length += 1;
    }
    let Long { start, symbols, .. } = LONG_CODES[length as usize];
    let after = (window - start) >> (32 - length);
    let symbol = SYMBOLS[symbols + after as usize];
    (u8::try_from(symbol).ok(), length)
}

const LENGTHS: [u8; END] = {
    let mut lengths = [0; END];
    let mut symbol = 0;
    while symbol < END {
        lengths[symbol] = CODE[symbol].1;
        symbol += 1;
    }
    lengths
};

/// The symbol and the length for every start of ten bits, or a length of zero when
/// the code is longer.
#[allow(clippy::cast_possible_truncation, reason = "a short code is a byte")]
static SHORT_CODES: [(u8, u8); 1 << SHORT] = {
    let mut table = [(0, 0); 1 << SHORT];
    let mut symbol = 0;
    while symbol < END {
        let (code, length) = CODE[symbol];
        if length as u32 <= SHORT {
            let free = SHORT - length as u32;
            let start = (code as usize) << free;
            let mut rest = 0;
            while rest < 1 << free {
                table[start + rest] = (symbol as u8, length);
                rest += 1;
            }
        }
        symbol += 1;
    }
    table
};

/// The codes of one length, with their first bit at the highest one.
#[derive(Clone, Copy)]
struct Long {
    start: u32,
    /// The first number after them.
    end: u32,
    /// Where [`SYMBOLS`] has the symbol of the first one.
    symbols: usize,
}

/// The codes of each length, whether there are any or not.
static LONG_CODES: [Long; LONGEST as usize + 1] = {
    let mut table = [Long {
        start: 0,
        end: 0,
        symbols: 0,
    }; LONGEST as usize + 1];
    let (mut length, mut start, mut symbols) = (1, 0_u64, 0);
    while length <= LONGEST {
        let mut count = 0;
        let mut symbol = 0;
        while symbol <= END {
            count += (CODE[symbol].1 as u32 == length) as usize;
            symbol += 1;
        }
        let end = start + ((count as u64) << (32 - length));
        #[allow(clippy::cast_possible_truncation, reason = "only the last end is cut")]
        let codes = Long {
            start: start as u32,
            end: end as u32,
            symbols,
        };
        table[length as usize] = codes;
        (length, start, symbols) = (length + 1, end, symbols + count);
    }
    table
};

/// The symbols in the order of their codes.
static SYMBOLS: [u16; END + 1] = {
    let mut symbols = [0; END + 1];
    let (mut length, mut count) = (1, 0);
    while length <= LONGEST {
        let mut symbol = 0;
        while symbol <= END {
            if CODE[symbol].1 as u32 == length {
                #[allow(clippy::cast_possible_truncation, reason = "there are 257")]
                let number = symbol as u16;
                symbols[count] = number;
                count += 1;
            }
            symbol += 1;
        }
        length += 1;
    }
    symbols
};
