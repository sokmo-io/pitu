//! Certificates for the tests, signed with their own key.
//!
//! The usual crate for this brings one for dates whose fixed version needs a
//! newer Rust than Pitu does. A certificate takes little code. See RFC 5280,
//! section 4.1, for its fields and ITU-T X.690 for the encoding.

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{self, KeySize};
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P384_SHA384_ASN1_SIGNING, EcdsaKeyPair,
    EcdsaSigningAlgorithm, Ed25519KeyPair, KeyPair, RSA_PKCS1_SHA256,
};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const BITS: u8 = 0x03;
const OCTETS: u8 = 0x04;
const NOTHING: u8 = 0x05;
const OBJECT: u8 = 0x06;
const TEXT: u8 = 0x0c;

const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OTHER_NAMES: &[u8] = &[0x55, 0x1d, 0x11];
const AUTHORITY_KEY: &[u8] = &[0x55, 0x1d, 0x23];

/// A type of key, with the names of its curve and its signatures.
#[derive(Debug)]
pub enum Kind {
    Ecdsa(&'static EcdsaSigningAlgorithm, &'static [u8], &'static [u8]),
    Ed25519,
}

/// The first one is for tests that need any key.
pub const KINDS: [Kind; 3] = [
    Kind::Ecdsa(
        &ECDSA_P256_SHA256_ASN1_SIGNING,
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02],
    ),
    Kind::Ecdsa(
        &ECDSA_P384_SHA384_ASN1_SIGNING,
        &[0x2b, 0x81, 0x04, 0x00, 0x22],
        &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03],
    ),
    Kind::Ed25519,
];

/// A new certificate for these names, as DER and PEM, and its key as PEM.
pub fn issue(kind: &Kind, names: &[&str]) -> (Vec<u8>, String, String) {
    let random = SystemRandom::new();
    let object = |name: &[u8]| part(OBJECT, &[name]);
    let (der, key) = match kind {
        Kind::Ecdsa(algorithm, curve, signature) => {
            let key = EcdsaKeyPair::generate_pkcs8(algorithm, &random).unwrap();
            let pair = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref()).unwrap();
            let kind = part(SEQUENCE, &[&object(EC_KEY), &object(curve)]);
            let signature = part(SEQUENCE, &[&object(signature)]);
            let body = body(&signature, &kind, pair.public_key().as_ref(), names, &LONG);
            let signed = pair.sign(&random, &body).unwrap();
            (certificate(&body, &signature, signed.as_ref()), key)
        }
        Kind::Ed25519 => {
            let key = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
            let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
            let kind = part(SEQUENCE, &[&object(&[0x2b, 0x65, 0x70])]);
            let body = body(&kind, &kind, pair.public_key().as_ref(), names, &LONG);
            let signed = pair.sign(&body);
            (certificate(&body, &kind, signed.as_ref()), key)
        }
    };
    let text = pem("CERTIFICATE", &der);
    (der, text, pem("PRIVATE KEY", key.as_ref()))
}

/// The same as [`issue`] with an RSA key of 2,048 bits.
#[allow(dead_code, reason = "not every test needs this type")]
pub fn issue_rsa(names: &[&str]) -> (Vec<u8>, String, String) {
    let pair = rsa::KeyPair::generate(KeySize::Rsa2048).unwrap();
    let kind = |last| {
        let name = [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, last];
        part(SEQUENCE, &[&part(OBJECT, &[&name]), &part(NOTHING, &[])])
    };
    let signature = kind(11);
    let body = body(
        &signature,
        &kind(1),
        pair.public_key().as_ref(),
        names,
        &LONG,
    );
    let mut signed = vec![0; pair.public_modulus_len()];
    let random = SystemRandom::new();
    pair.sign(&RSA_PKCS1_SHA256, &random, &body, &mut signed)
        .unwrap();
    let der = certificate(&body, &signature, &signed);
    let text = pem("CERTIFICATE", &der);
    (
        der,
        text,
        pem("PRIVATE KEY", pair.as_der().unwrap().as_ref()),
    )
}

/// A certificate in PEM that an authority with a PKCS #8 key issues for the
/// P-256 key of someone else. The dates are in the format `20261228100000Z`.
#[allow(dead_code, reason = "not every test has an authority")]
pub fn issue_for(
    authority: &[u8],
    public: &[u8],
    names: &[&str],
    dates: [&str; 2],
    serial: u8,
) -> String {
    let Kind::Ecdsa(algorithm, curve, signature) = &KINDS[0] else {
        unreachable!()
    };
    let random = SystemRandom::new();
    let pair = EcdsaKeyPair::from_pkcs8(algorithm, authority).unwrap();
    let object = |name: &[u8]| part(OBJECT, &[name]);
    let kind = part(SEQUENCE, &[&object(EC_KEY), &object(curve)]);
    let signature = part(SEQUENCE, &[&object(signature)]);
    let facts = Facts {
        dates: dates.map(|date| (0x18, date)),
        serial,
    };
    let body = body(&signature, &kind, public, names, &facts);
    let signed = pair.sign(&random, &body).unwrap();
    pem(
        "CERTIFICATE",
        &certificate(&body, &signature, signed.as_ref()),
    )
}

/// A certificate that is good between two dates, and its key, both as PEM.
#[allow(dead_code, reason = "not every test is about dates")]
pub fn issue_between(names: &[&str], dates: [&str; 2]) -> (String, String) {
    let Kind::Ecdsa(algorithm, ..) = &KINDS[0] else {
        unreachable!()
    };
    let key = EcdsaKeyPair::generate_pkcs8(algorithm, &SystemRandom::new()).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(algorithm, key.as_ref()).unwrap();
    let certificate = issue_for(key.as_ref(), pair.public_key().as_ref(), names, dates, 2);
    (certificate, pem("PRIVATE KEY", key.as_ref()))
}

struct Facts<'a> {
    dates: [(u8, &'a str); 2],
    serial: u8,
}

/// For tests that are not about dates.
const LONG: Facts<'_> = Facts {
    dates: [(0x17, "750101000000Z"), (0x18, "40960101000000Z")],
    serial: 1,
};

/// Everything that the signature covers.
fn body(signature: &[u8], kind: &[u8], key: &[u8], names: &[&str], facts: &Facts<'_>) -> Vec<u8> {
    let name = [part(OBJECT, &[COMMON_NAME]), part(TEXT, &[b"test"])].concat();
    let name = part(SEQUENCE, &[&part(SET, &[&part(SEQUENCE, &[&name])])]);
    let dates = facts
        .dates
        .map(|(kind, date)| part(kind, &[date.as_bytes()]));
    let names: Vec<_> = names
        .iter()
        .map(|name| part(0x82, &[name.as_bytes()]))
        .collect();
    let names = part(OCTETS, &[&part(SEQUENCE, &[&names.concat()])]);
    let names = part(SEQUENCE, &[&part(OBJECT, &[OTHER_NAMES]), &names]);
    let authority = part(OCTETS, &[&part(SEQUENCE, &[&part(0x80, &[b"authority"])])]);
    let authority = part(SEQUENCE, &[&part(OBJECT, &[AUTHORITY_KEY]), &authority]);
    part(
        SEQUENCE,
        &[
            // Version 3, and a serial number.
            &part(0xa0, &[&part(INTEGER, &[&[2]])]),
            &part(INTEGER, &[&[facts.serial]]),
            signature,
            &name,
            &part(SEQUENCE, &[&dates.concat()]),
            &name,
            &part(SEQUENCE, &[kind, &part(BITS, &[&[0], key])]),
            &part(0xa3, &[&part(SEQUENCE, &[&names, &authority])]),
        ],
    )
}

fn certificate(body: &[u8], kind: &[u8], signature: &[u8]) -> Vec<u8> {
    part(SEQUENCE, &[body, kind, &part(BITS, &[&[0], signature])])
}

/// One value: its type, its length and its content.
fn part(kind: u8, content: &[&[u8]]) -> Vec<u8> {
    let content = content.concat();
    let mut part = vec![kind];
    match u8::try_from(content.len()) {
        Ok(length @ 0..=127) => part.push(length),
        Ok(length) => part.extend([0x81, length]),
        Err(_) => {
            part.push(0x82);
            part.extend(u16::try_from(content.len()).unwrap().to_be_bytes());
        }
    }
    part.extend(content);
    part
}

fn pem(label: &str, der: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = format!("-----BEGIN {label}-----\n");
    // 48 bytes make a line of 64 letters.
    for line in der.chunks(48) {
        for three in line.chunks(3) {
            let byte = |at| u32::from(three.get(at).copied().unwrap_or(0));
            let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
            for letter in 0..4 {
                let index = usize::try_from(bits >> (18 - 6 * letter) & 63).unwrap();
                let filled = letter <= three.len();
                text.push(if filled {
                    char::from(LETTERS[index])
                } else {
                    '='
                });
            }
        }
        text.push('\n');
    }
    text + &format!("-----END {label}-----\n")
}
