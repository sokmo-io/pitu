//! The few facts of a certificate that its renewal needs.
//!
//! rustls checks certificates, but does not tell when they expire. This reader
//! takes them from the outside, so it refuses whatever it does not expect.

use crate::acme::base64url;
use crate::dates::{digits, unix};

const INTEGER: u8 = 0x02;
const OCTETS: u8 = 0x04;
const OID: u8 = 0x06;
const UTC_TIME: u8 = 0x17;
const GENERAL_TIME: u8 = 0x18;
const SEQUENCE: u8 = 0x30;
/// The version and the extensions, inside a certificate.
const VERSION: u8 = 0xa0;
const EXTENSIONS: u8 = 0xa3;
/// The key identifier, inside the extension about the issuer.
const KEY_ID: u8 = 0x80;
/// 2.5.29.35, the authority key identifier.
const AUTHORITY: &[u8] = &[0x55, 0x1d, 0x23];

/// When a certificate is valid, and how its issuer calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts<'a> {
    /// The first second in which it is valid, since 1970.
    pub from: u64,
    /// The last second in which it is valid, since 1970.
    pub until: u64,
    serial: &'a [u8],
    authority: Option<&'a [u8]>,
}

impl<'a> Facts<'a> {
    /// Read a certificate in DER. Returns nothing if it has another structure.
    pub fn read(der: &'a [u8]) -> Option<Self> {
        let mut whole = Reader(der);
        let mut certificate = Reader(whole.expect(SEQUENCE)?);
        let mut fields = Reader(certificate.expect(SEQUENCE)?);
        let (tag, value) = fields.next()?;
        let serial = match tag {
            VERSION => fields.expect(INTEGER)?,
            INTEGER => value,
            _ => return None,
        };
        // The algorithm of the signature, then the issuer.
        fields.expect(SEQUENCE)?;
        fields.expect(SEQUENCE)?;
        let mut validity = Reader(fields.expect(SEQUENCE)?);
        let from = date(validity.next()?)?;
        let until = date(validity.next()?)?;
        let mut authority = None;
        while let Some((tag, value)) = fields.next() {
            if tag == EXTENSIONS {
                authority = find_authority(value);
            }
        }
        let complete = whole.0.is_empty() && fields.0.is_empty() && !serial.is_empty();
        (complete && from <= until).then_some(Self {
            from,
            until,
            serial,
            authority,
        })
    }

    /// The name of the certificate for ACME Renewal Information, RFC 9773,
    /// section 4.1. Only letters, digits, hyphens, underscores and one dot.
    pub fn renewal_id(&self) -> Option<String> {
        let authority = base64url(self.authority?);
        Some(format!("{authority}.{}", base64url(self.serial)))
    }

    /// For how many seconds it is valid in total.
    pub fn lifetime(&self) -> u64 {
        self.until - self.from
    }
}

fn find_authority(extensions: &[u8]) -> Option<&[u8]> {
    let mut list = Reader(Reader(extensions).expect(SEQUENCE)?);
    while let Some((SEQUENCE, extension)) = list.next() {
        let mut extension = Reader(extension);
        if extension.expect(OID)? != AUTHORITY {
            continue;
        }
        // A flag can come first, which says that the extension is critical.
        let (mut tag, mut value) = extension.next()?;
        if tag != OCTETS {
            (tag, value) = extension.next()?;
        }
        let mut names = Reader((tag == OCTETS).then_some(value)?);
        let id = Reader(names.expect(SEQUENCE)?).expect(KEY_ID)?;
        return (!id.is_empty()).then_some(id);
    }
    None
}

fn date((tag, mut text): (u8, &[u8])) -> Option<u64> {
    let text = &mut text;
    let year = match tag {
        // RFC 5280, section 4.1.2.5.1: 50 to 99 are in the last century.
        UTC_TIME => match digits(text, 2)? {
            year @ 50.. => 1900 + year,
            year => 2000 + year,
        },
        GENERAL_TIME => digits(text, 4)?,
        _ => return None,
    };
    let date = [year, digits(text, 2)?, digits(text, 2)?];
    let time = [digits(text, 2)?, digits(text, 2)?, digits(text, 2)?];
    (*text == b"Z").then(|| unix(date, time)).flatten()
}

/// Reads one element after the other.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn next(&mut self) -> Option<(u8, &'a [u8])> {
        let (&tag, rest) = self.0.split_first()?;
        let (&first, mut rest) = rest.split_first()?;
        let mut length = usize::from(first);
        if first >= 0x80 {
            // Three bytes are more than any certificate needs.
            let count = usize::from(first & 0x7f);
            if !(1..=3).contains(&count) {
                return None;
            }
            let (bytes, after) = rest.split_at_checked(count)?;
            length = bytes.iter().fold(0, |sum, &b| sum << 8 | usize::from(b));
            rest = after;
        }
        let (value, rest) = rest.split_at_checked(length)?;
        self.0 = rest;
        Some((tag, value))
    }

    fn expect(&mut self, expected: u8) -> Option<&'a [u8]> {
        let (tag, value) = self.next()?;
        (tag == expected).then_some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(tag: u8, value: &[u8]) -> Vec<u8> {
        let mut part = vec![tag, 0x82];
        part.extend(u16::try_from(value.len()).unwrap().to_be_bytes());
        part.extend(value);
        part
    }

    /// The example in RFC 9773, section 4.1.
    fn example(version: bool, dates: [(u8, &str); 2], critical: bool) -> Vec<u8> {
        let mut fields = Vec::new();
        if version {
            fields.extend(part(VERSION, &part(INTEGER, &[2])));
        }
        fields.extend(part(INTEGER, &[0x00, 0x87, 0x65, 0x43, 0x21]));
        fields.extend(part(SEQUENCE, &[]));
        fields.extend(part(SEQUENCE, &[]));
        let dates = dates.map(|(tag, text)| part(tag, text.as_bytes())).concat();
        fields.extend(part(SEQUENCE, &dates));
        fields.extend(part(SEQUENCE, &[]));
        fields.extend(part(SEQUENCE, &[]));
        let id = [
            0x69, 0x88, 0x5b, 0x6b, 0x87, 0x46, 0x40, 0x41, 0xe1, 0xb3, 0x7b, 0x84, 0x7b, 0xa0,
            0xae, 0x2c, 0xde, 0x01, 0xc8, 0xd4,
        ];
        let other = part(OID, &[0x55, 0x1d, 0x0f]);
        let mut authority = part(OID, AUTHORITY);
        if critical {
            authority.extend(part(0x01, &[0xff]));
        }
        authority.extend(part(OCTETS, &part(SEQUENCE, &part(KEY_ID, &id))));
        let list = [part(SEQUENCE, &other), part(SEQUENCE, &authority)].concat();
        fields.extend(part(EXTENSIONS, &part(SEQUENCE, &list)));
        part(SEQUENCE, &part(SEQUENCE, &fields))
    }

    const DATES: [(u8, &str); 2] = [
        (UTC_TIME, "700101000010Z"),
        (GENERAL_TIME, "20261222000000Z"),
    ];

    #[test]
    fn reads_dates_and_the_name_for_the_issuer() {
        for (version, critical) in [(true, false), (true, true), (false, false)] {
            let der = example(version, DATES, critical);
            let facts = Facts::read(&der).unwrap();
            assert_eq!((facts.from, facts.until), (10, 1_797_897_600));
            assert_eq!(facts.lifetime(), 1_797_897_590);
            let id = facts.renewal_id().unwrap();
            assert_eq!(id, "aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE");
        }
    }

    #[test]
    fn refuses_anything_else_without_a_panic() {
        let der = example(true, DATES, false);
        for end in 0..der.len() {
            assert_eq!(Facts::read(&der[..end]), None, "{end}");
        }
        for index in 0..der.len() {
            for bit in 0..8 {
                let mut der = der.clone();
                der[index] ^= 1 << bit;
                let _ = Facts::read(&der).map(|facts| facts.renewal_id());
            }
        }
        for dates in [
            [DATES[1], DATES[0]],
            [DATES[0], (UTC_TIME, "261222000000")],
            [DATES[0], (UTC_TIME, "261222000000+0100")],
            [DATES[0], (GENERAL_TIME, "261222000000Z")],
            [DATES[0], (GENERAL_TIME, "20261322000000Z")],
            [DATES[0], (INTEGER, "20261222000000Z")],
        ] {
            assert_eq!(Facts::read(&example(true, dates, false)), None, "{dates:?}");
        }
        for der in [&[0x30, 0x80][..], &[0x30, 0x84, 0, 0, 0, 0], &[0x30, 0xff]] {
            assert_eq!(Facts::read(der), None);
        }
    }
}
