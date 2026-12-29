use super::*;
use http::{Method, Request};

#[test]
fn one_list_and_one_quality_for_gzip() {
    for (lines, expected) in [
        (&[][..], false),
        (&[""], false),
        (&[" , , "], false),
        (&["gzip"], true),
        (&["*"], true),
        (&["br, GZip ; Q=0"], false),
        (&["gzip;q=0.", "*;q=1"], false),
        (&["*;Q=0, x-GZIP; q=0.001"], true),
        (&["*, X-Gzip;q=0.000"], false),
        (&["gzip;q=1.000,br"], true),
        (&["gzip;q=0, x-gzip"], false),
        (&["gzip, gzip;q=0"], false),
        (&["br,", "", "gzip ,"], true),
        (&["gzip, br;Q=1.1"], false),
        (&["gzip; q=.1"], false),
        (&["gzip;q=0.0001"], false),
        (&["gzip;q=0x1"], false),
        (&["gzip; q=1; q=0"], false),
        (&["gzip; q = 1"], false),
        (&["*, g zip"], false),
        (&["gzip, ;"], false),
        (&["gzip;level=1"], false),
        (&["gzip;q=00"], false),
        (&["identity;q=0, zstd"], false),
        (&["gzip,identity;q=0"], true),
        (&["gzip", &"a".repeat(1019)], true),
        (&["gzip", &"a".repeat(1020)], false),
        (&[&"gzip,".repeat(10000)], false),
    ] {
        assert_eq!(
            accepts_gzip(lines.iter().map(|s| s.as_bytes())),
            expected,
            "{lines:?}"
        );
    }
}

fn answer(
    method: Method,
    version: Version,
    request: &[(&str, &str)],
    status: u16,
    fields: &[(&str, &str)],
) -> (bool, HeaderMap) {
    let mut ask = Request::builder().method(method).version(version);
    for &(name, value) in request {
        ask = ask.header(name, value);
    }
    let parts = ask.body(()).unwrap().into_parts().0;
    let mut response = Response::builder().status(status);
    for &(name, value) in fields {
        response = response.header(name, value);
    }
    let mut response = response.body(()).unwrap();
    let compress =
        Offer::application(&parts, true).is_some_and(|offer| offer.prepare(&mut response, None));
    (compress, response.into_parts().0.headers)
}

const ACCEPT: (&str, &str) = ("accept-encoding", "gzip");
const TYPE: (&str, &str) = ("content-type", "text/html; charset=utf-8");
const TAG: (&str, &str) = ("etag", r#""a,b""#);
const WEAK: &str = r#"W/"a,b""#;

#[test]
fn only_the_listed_types_and_whole_unprotected_answers() {
    for (name, value) in [
        ("content-type", "text/plain"),
        ("content-encoding", "identity"),
        ("cache-control", "private, NO-TRANSFORM"),
        ("x-accel-buffering", " NO "),
        ("content-range", "bytes 0-511/900"),
        ("content-digest", "x"),
        ("repr-digest", "x"),
        ("content-md5", "x"),
        ("signature-input", "x"),
        ("content-length", "511"),
        ("content-length", "invalid"),
    ] {
        let (yes, h) = answer(
            Method::GET,
            Version::HTTP_11,
            &[ACCEPT],
            200,
            &[TYPE, TAG, ("cache-control", "private"), (name, value)],
        );
        assert!(!yes && !h.contains_key(VARY), "{name}");
        assert_eq!(h[ETAG], TAG.1);
    }
    for kind in [
        "text/event-stream",
        "text/csv",
        "text/html, text/plain",
        "text/html; a=b, text/event-stream",
        "image/png",
        "font/woff",
        "",
    ] {
        assert!(
            !answer(
                Method::GET,
                Version::HTTP_2,
                &[ACCEPT],
                200,
                &[("content-type", kind)]
            )
            .0,
            "{kind}"
        );
    }
    for kind in TYPES {
        assert!(
            answer(
                Method::GET,
                Version::HTTP_2,
                &[ACCEPT],
                200,
                &[("content-type", kind), ("content-length", "512")]
            )
            .0,
            "{kind}"
        );
    }
    for code in 100..600 {
        let (yes, h) = answer(Method::GET, Version::HTTP_11, &[ACCEPT], code, &[TYPE]);
        assert_eq!(yes, !matches!(code,100..=199|204..=206|304), "{code}");
        assert_eq!(h.contains_key(VARY), yes || code == 304);
    }
    for version in [Version::HTTP_10, Version::HTTP_09, Version::HTTP_3] {
        assert!(!answer(Method::GET, version, &[ACCEPT], 200, &[TYPE]).0);
    }
}

#[test]
fn vary_and_validators_are_decided_before_taking_a_compressor() {
    for (request, weak) in [
        (&[][..], false),
        (&[ACCEPT], true),
        (&[ACCEPT, ("range", "bytes=0-")], false),
        (&[ACCEPT, ("if-range", "bad")], false),
        (&[ACCEPT, ("if-match", "*")], false),
    ] {
        for method in [Method::GET, Method::HEAD] {
            let head = method == Method::HEAD;
            let (yes, h) = answer(
                method,
                Version::HTTP_11,
                request,
                200,
                &[
                    TYPE,
                    TAG,
                    ("vary", "Origin"),
                    ("vary", "Cookie"),
                    ("content-length", "512"),
                    ("accept-ranges", "bytes"),
                ],
            );
            assert_eq!(yes, weak && !head);
            assert_eq!(h[ETAG], if weak { WEAK } else { TAG.1 });
            assert_eq!(h.contains_key(CONTENT_LENGTH), !(weak && head));
            assert_eq!(h[ACCEPT_RANGES], "bytes");
            assert_eq!(
                h.get_all(VARY).iter().collect::<Vec<_>>(),
                ["Origin", "Cookie", "Accept-Encoding"]
            );
        }
    }
    for vary in ["Origin, *", "accept-ENCODING, Foo"] {
        let (_, h) = answer(
            Method::GET,
            Version::HTTP_11,
            &[ACCEPT],
            200,
            &[TYPE, ("vary", "Cookie"), ("vary", vary), ("etag", WEAK)],
        );
        assert_eq!(h.get_all(VARY).iter().count(), 2);
        assert_eq!(h[ETAG], WEAK);
    }
    for tags in [
        &[TAG, TAG][..],
        &[("etag", "bad")],
        &[("etag", r#""a", "b""#)],
    ] {
        let (yes, h) = answer(
            Method::GET,
            Version::HTTP_11,
            &[ACCEPT],
            200,
            &[&[TYPE][..], tags].concat(),
        );
        assert!(yes && !h.contains_key(ETAG));
    }
}

#[test]
fn only_a_matching_weak_validator_weakens_an_application_304() {
    for (name, value, weak) in [
        ("if-none-match", r#""z,zz", W/"a,b", "c""#, true),
        ("if-none-match", WEAK, true),
        ("if-none-match", TAG.1, false),
        ("if-none-match", "*", false),
        ("if-none-match", r#"W/"a""#, false),
        ("if-modified-since", "Sun, 06 Nov 1994 08:49:37 GMT", false),
    ] {
        let (yes, h) = answer(
            Method::GET,
            Version::HTTP_11,
            &[ACCEPT, (name, value)],
            304,
            &[TAG],
        );
        assert!(!yes);
        assert_eq!(h[VARY], "Accept-Encoding");
        assert_eq!(h[ETAG], if weak { WEAK } else { TAG.1 });
    }
}

#[test]
fn a_cached_weak_tag_on_another_line_counts_even_without_an_offer() {
    for other in [r#""other""#, r#"W/"other""#] {
        let (_, h) = answer(
            Method::GET,
            Version::HTTP_2,
            &[("if-none-match", other), ("if-none-match", WEAK)],
            304,
            &[TAG],
        );
        assert_eq!(h[ETAG], WEAK);
        assert_eq!(h[VARY], "Accept-Encoding");
    }
}

#[test]
fn damage_cannot_be_trimmed_into_an_offer() {
    for value in [
        b"gzip\r".as_slice(),
        b"gzip\n",
        b"gzip\x0c",
        b"gzip;\x0bq=1",
        b"gzip,\x80",
    ] {
        assert!(!accepts_gzip([value]), "{value:?}");
    }
}

#[test]
fn revalidated_files_use_the_type_and_length_of_the_get() {
    for (kind, length, eligible) in [
        ("text/css", 512, true),
        ("text/css", 511, false),
        ("image/jpeg", 5000, false),
    ] {
        for accept in ["gzip", "identity"] {
            for condition in ["if-modified-since", "if-none-match"] {
                let parts = Request::get("/")
                    .header(ACCEPT_ENCODING, accept)
                    .header(condition, "*")
                    .body(())
                    .unwrap()
                    .into_parts()
                    .0;
                let offer = Offer::file(&parts, file_varies(kind, length)).unwrap();
                let mut response = Response::builder()
                    .status(304)
                    .header(ETAG, TAG.1)
                    .body(())
                    .unwrap();
                assert!(!offer.prepare(&mut response, Some(0)));
                assert_eq!(response.headers().contains_key(VARY), eligible);
                assert_eq!(
                    response.headers()[ETAG],
                    if eligible && accept == "gzip" {
                        WEAK
                    } else {
                        TAG.1
                    }
                );
            }
        }
    }
}

#[test]
fn compression_must_not_hide_a_damaged_length() {
    for fields in [
        &[TYPE, ("content-length", "+512")][..],
        &[TYPE, ("content-length", "512"), ("content-length", "1")],
        &[TYPE, ("content-length", "18446744073709551616")],
    ] {
        let (yes, headers) = answer(Method::GET, Version::HTTP_11, &[ACCEPT], 200, fields);
        assert!(!yes && !headers.contains_key(VARY), "{fields:?}");
    }
}

#[test]
fn a_quoted_cache_parameter_is_not_a_directive() {
    for (value, allowed) in [
        (r#"private="Cookie,no-transform,Other""#, true),
        (r#"private="Cookie,Other", no-transform"#, false),
        (r#"extension="one\",no-transform,two""#, true),
        (r#"extension="unterminated"#, false),
    ] {
        let (yes, _) = answer(
            Method::GET,
            Version::HTTP_11,
            &[ACCEPT],
            200,
            &[TYPE, ("cache-control", value)],
        );
        assert_eq!(yes, allowed, "{value}");
    }
}
