//! Certificates for the tests, signed with their own key.
//!
//! The usual crate for this brings one for dates whose fixed version needs a
//! newer Rust than Pitu does. A certificate takes little code. See RFC 5280,
//! section 4.1, for its fields and ITU-T X.690 for the encoding.

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{
    ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P384_SHA384_ASN1_SIGNING, EcdsaKeyPair,
    EcdsaSigningAlgorithm, Ed25519KeyPair, KeyPair,
};

const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const BITS: u8 = 0x03;
const OCTETS: u8 = 0x04;
const OBJECT: u8 = 0x06;
const TEXT: u8 = 0x0c;

const EC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
const OTHER_NAMES: &[u8] = &[0x55, 0x1d, 0x11];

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
            let body = body(&signature, &kind, pair.public_key().as_ref(), names);
            let signed = pair.sign(&random, &body).unwrap();
            (certificate(&body, &signature, signed.as_ref()), key)
        }
        Kind::Ed25519 => {
            let key = Ed25519KeyPair::generate_pkcs8(&random).unwrap();
            let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).unwrap();
            let kind = part(SEQUENCE, &[&object(&[0x2b, 0x65, 0x70])]);
            let body = body(&kind, &kind, pair.public_key().as_ref(), names);
            let signed = pair.sign(&body);
            (certificate(&body, &kind, signed.as_ref()), key)
        }
    };
    let text = pem("CERTIFICATE", &der);
    (der, text, pem("PRIVATE KEY", key.as_ref()))
}

/// Everything that the signature covers.
fn body(signature: &[u8], kind: &[u8], key: &[u8], names: &[&str]) -> Vec<u8> {
    let name = [part(OBJECT, &[COMMON_NAME]), part(TEXT, &[b"test"])].concat();
    let name = part(SEQUENCE, &[&part(SET, &[&part(SEQUENCE, &[&name])])]);
    let dates = [
        part(0x17, &[b"750101000000Z"]),
        part(0x18, &[b"40960101000000Z"]),
    ];
    let names: Vec<_> = names
        .iter()
        .map(|name| part(0x82, &[name.as_bytes()]))
        .collect();
    let names = part(OCTETS, &[&part(SEQUENCE, &[&names.concat()])]);
    let names = part(SEQUENCE, &[&part(OBJECT, &[OTHER_NAMES]), &names]);
    part(
        SEQUENCE,
        &[
            // Version 3, and a serial number.
            &part(0xa0, &[&part(INTEGER, &[&[2]])]),
            &part(INTEGER, &[&[1]]),
            signature,
            &name,
            &part(SEQUENCE, &[&dates.concat()]),
            &name,
            &part(SEQUENCE, &[kind, &part(BITS, &[&[0], key])]),
            &part(0xa3, &[&part(SEQUENCE, &[&names])]),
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
