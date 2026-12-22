//! The formats that ACME needs: base64, PEM and a certificate request.

use aws_lc_rs::error::Unspecified;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8], alphabet: &[u8; 64]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let byte = |index: usize| u32::from(group.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..=group.len() {
            let value = bits >> (18 - 6 * index) & 0x3f;
            // Six bits are always inside the alphabet.
            text.push(char::from(alphabet[value as usize]));
        }
    }
    text
}

/// Base64 for URLs, without padding, as in RFC 7515.
pub(crate) fn base64url(bytes: &[u8]) -> String {
    base64(bytes, URL)
}

/// One section of a PEM file.
pub(super) fn pem(label: &str, der: &[u8]) -> String {
    let mut body = base64(der, STANDARD);
    while body.len() % 4 != 0 {
        body.push('=');
    }
    let mut text = format!("-----BEGIN {label}-----\n");
    let mut rest = body.as_str();
    while !rest.is_empty() {
        let (line, after) = rest.split_at(rest.len().min(64));
        text.push_str(line);
        text.push('\n');
        rest = after;
    }
    text + "-----END " + label + "-----\n"
}

fn der(tag: u8, value: &[&[u8]]) -> Vec<u8> {
    let length: usize = value.iter().map(|part| part.len()).sum();
    let mut out = vec![tag];
    match u8::try_from(length) {
        Ok(short) if short < 0x80 => out.push(short),
        _ => {
            let bytes = length.to_be_bytes();
            let start = bytes.iter().position(|&b| b != 0).unwrap_or(0);
            let bytes = &bytes[start..];
            // A length has at most eight bytes.
            out.push(0x80 | u8::try_from(bytes.len()).unwrap_or(8));
            out.extend(bytes);
        }
    }
    for part in value {
        out.extend(*part);
    }
    out
}

/// A certificate request for these names, RFC 2986. The names are only in the
/// extension, because the common name is out of use and too short for some.
pub(super) fn request(key: &EcdsaKeyPair, names: &[String]) -> Result<Vec<u8>, Unspecified> {
    // id-ecPublicKey on prime256v1, ecdsa-with-SHA256, extensionRequest and
    // subjectAltName, each with its tag and length.
    const KEY_TYPE: &[u8] = &[
        0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86,
        0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    const SIGNATURE_TYPE: &[u8] = &[
        0x30, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
    ];
    const EXTENSIONS: &[u8] = &[
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e,
    ];
    const NAMES: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];
    const CRITICAL: &[u8] = &[0x01, 0x01, 0xff];

    let names: Vec<_> = names
        .iter()
        .map(|name| der(0x82, &[name.as_bytes()]))
        .collect();
    let names: Vec<_> = names.iter().map(Vec::as_slice).collect();
    let names = der(0x04, &[&der(0x30, &names)]);
    let extension = der(0x30, &[NAMES, CRITICAL, &names]);
    let values = der(0x31, &[&der(0x30, &[&extension])]);
    let attributes = der(0xa0, &[&der(0x30, &[EXTENSIONS, &values])]);
    let public = der(0x03, &[&[0], key.public_key().as_ref()]);
    let public = der(0x30, &[KEY_TYPE, &public]);
    // Version 0 and an empty subject come first.
    let info = der(
        0x30,
        &[&[0x02, 0x01, 0x00, 0x30, 0x00], &public, &attributes],
    );
    let signature = key.sign(&SystemRandom::new(), &info)?;
    let signature = der(0x03, &[&[0], signature.as_ref()]);
    Ok(der(0x30, &[&info, SIGNATURE_TYPE, &signature]))
}

/// A new P-256 key in PKCS #8.
pub(super) fn new_key() -> Result<Vec<u8>, Unspecified> {
    let random = SystemRandom::new();
    let key = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random)?;
    Ok(key.as_ref().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_follows_rfc_4648() {
        for (bytes, expected) in [
            (&b""[..], ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg"),
            (b"fooba", "Zm9vYmE"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xfb, 0xff, 0xfe], "-__-"),
        ] {
            assert_eq!(base64url(bytes), expected);
        }
        assert_eq!(base64(&[0xfb, 0xff, 0xfe], STANDARD), "+//+");
    }

    #[test]
    fn pem_has_padding_and_short_lines() {
        let expected = "-----BEGIN X-----\nZg==\n-----END X-----\n";
        assert_eq!(pem("X", b"f"), expected);
        assert_eq!(pem("X", &[0; 48]).lines().count(), 3);
        assert_eq!(pem("X", &[0; 49]).lines().count(), 4);
    }

    #[test]
    fn lengths_are_as_short_as_possible() {
        assert_eq!(der(4, &[&[0; 127]])[..2], [4, 0x7f]);
        assert_eq!(der(4, &[&[0; 128]])[..3], [4, 0x81, 0x80]);
        assert_eq!(der(4, &[&[0; 200], &[0; 100]])[..4], [4, 0x82, 0x01, 0x2c]);
    }
}
