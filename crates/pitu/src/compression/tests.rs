use super::*;
use http::{Method, Request};

#[test]
fn one_list_and_one_quality_for_each_encoding() {
    for encoding in Encoding::ALL {
        let name = encoding.name();
        for (lines, expected) in [
            (&[][..], false),
            (&[""], false),
            (&[" , , "], false),
            (&[name], true),
            (&[&format!("br, {name} ; Q=0")], false),
            (&[&format!("{name};q=1.000,br")], true),
            (&[&format!("{name}, {name};q=0")], false),
            (&["br,", "", &format!("{name} ,")], true),
            (&[&format!("{name}, br;Q=1.1")], false),
            (&[&format!("{name}; q=.1")], false),
            (&[&format!("{name};q=0.0001")], false),
            (&[&format!("{name};q=0x1")], false),
            (&[&format!("{name}; q=1; q=0")], false),
            (&[&format!("{name}; q = 1")], false),
            (&[&format!("{name}, ;")], false),
            (&[&format!("{name};level=1")], false),
            (&[&format!("{name};q=00")], false),
            (&[&format!("{name},identity;q=0")], true),
            (&[name, &"a".repeat(1019)], true),
            (&[name, &"a".repeat(1020)], false),
            (&[&format!("{name},").repeat(10000)], false),
        ] {
            let values = lines.iter().map(|s| s.as_bytes());
            assert_eq!(
                preferred(values.clone()),
                expected.then_some(encoding),
                "{lines:?}"
            );
            if encoding == Encoding::Gzip {
                assert_eq!(accepts_gzip(values), expected, "{lines:?}");
            }
        }
    }
}

#[test]
fn a_named_refusal_includes_aliases_and_wins_over_the_wildcard() {
    for (lines, expected) in [
        (&["*"][..], true),
        (&["br, GZip ; Q=0"], false),
        (&["gzip;q=0.", "*;q=1"], false),
        (&["*;Q=0, x-GZIP; q=0.001"], true),
        (&["*, X-Gzip;q=0.000"], false),
        (&["gzip;q=0, x-gzip"], false),
        (&["*, g zip"], false),
        (&["identity;q=0, zstd"], false),
    ] {
        assert_eq!(
            accepts_gzip(lines.iter().map(|s| s.as_bytes())),
            expected,
            "{lines:?}"
        );
    }
}

#[test]
fn named_weights_override_the_wildcard_across_fields() {
    use Encoding::{Gzip, Zstd};
    for (lines, expected) in [
        (&["*"][..], Some(Zstd)),
        (&["gzip;Q=0", "zstd;q=0", "*"], None),
        (&["zstd;q=0.", "*;q=1"], Some(Gzip)),
        (&["*;q=0.1", "gzip;q=0.100"], Some(Zstd)),
        (&["*;q=0.9", "zstd;q=0.89"], Some(Gzip)),
        (&["X-GZIP;Q=0.010", "zstd;q=0.009"], Some(Gzip)),
        (&["X-GZIP;Q=0.010", "zstd;q=0.01"], Some(Zstd)),
        (&["gzip;q=0.1, zstd", "ZSTD;Q=0"], Some(Gzip)),
        (&["gzip;q=0.5, zstd", "zstd;q=0.4"], Some(Gzip)),
        (&["gzip, *", "x-gzip;Q=0, zstd;Q=0"], None),
        (&["zstd, gzip;q=1.001"], None),
        (&["zstd, br;q=.4"], None),
        (&["zstd", &"a".repeat(1019)], Some(Zstd)),
        (&["zstd", &"a".repeat(1020)], None),
    ] {
        let values = lines.iter().map(|line| line.as_bytes());
        assert_eq!(preferred(values.clone()), expected, "{lines:?}");
        assert_eq!(preferred(values.rev()), expected, "{lines:?}");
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
    let compress = Offer::application(&parts, true)
        .is_some_and(|offer| offer.prepare(&mut response, None).is_some());
    (compress, response.into_parts().0.headers)
}

const TYPE: (&str, &str) = ("content-type", "text/html; charset=utf-8");
const TAG: (&str, &str) = ("etag", r#""a,b""#);
const WEAK: &str = r#"W/"a,b""#;

#[test]
fn only_the_listed_types_and_whole_unprotected_answers() {
    for encoding in Encoding::ALL {
        let accept = ("accept-encoding", encoding.name());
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
                &[accept],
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
                    &[accept],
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
                    &[accept],
                    200,
                    &[("content-type", kind), ("content-length", "512")]
                )
                .0,
                "{kind}"
            );
        }
        for code in 100..600 {
            let (yes, h) = answer(Method::GET, Version::HTTP_11, &[accept], code, &[TYPE]);
            assert_eq!(yes, !matches!(code,100..=199|204..=206|304), "{code}");
            assert_eq!(h.contains_key(VARY), yes || code == 304);
        }
        for version in [Version::HTTP_10, Version::HTTP_09, Version::HTTP_3] {
            assert!(!answer(Method::GET, version, &[accept], 200, &[TYPE]).0);
        }
    }
}

#[test]
fn vary_and_validators_are_decided_before_taking_a_compressor() {
    for encoding in Encoding::ALL {
        let accept = ("accept-encoding", encoding.name());
        for (request, weak) in [
            (&[][..], false),
            (&[accept], true),
            (&[accept, ("range", "bytes=0-")], false),
            (&[accept, ("if-range", "bad")], false),
            (&[accept, ("if-match", "*")], false),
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
        for vary in ["*", "Origin, *", "accept-ENCODING, Foo"] {
            let (_, h) = answer(
                Method::GET,
                Version::HTTP_11,
                &[accept],
                200,
                &[TYPE, ("vary", "Cookie"), ("vary", vary), ("etag", WEAK)],
            );
            assert_eq!(h.get_all(VARY).iter().collect::<Vec<_>>(), ["Cookie", vary]);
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
                &[accept],
                200,
                &[&[TYPE][..], tags].concat(),
            );
            assert!(yes && !h.contains_key(ETAG));
        }
    }
}

#[test]
fn only_a_matching_weak_validator_weakens_an_application_304() {
    for encoding in Encoding::ALL {
        let accept = ("accept-encoding", encoding.name());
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
                &[accept, (name, value)],
                304,
                &[TAG],
            );
            assert!(!yes);
            assert_eq!(h[VARY], "Accept-Encoding");
            assert_eq!(h[ETAG], if weak { WEAK } else { TAG.1 });
        }
    }
}

#[test]
fn a_cached_weak_tag_on_another_line_counts_even_without_an_offer() {
    for other in [r#""other""#, r#"W/"other""#] {
        for method in [Method::GET, Method::HEAD] {
            let (_, h) = answer(
                method,
                Version::HTTP_2,
                &[("if-none-match", other), ("if-none-match", WEAK)],
                304,
                &[TAG, ("content-length", "4096")],
            );
            assert_eq!(h[ETAG], WEAK);
            assert_eq!(h[VARY], "Accept-Encoding");
            assert!(!h.contains_key(CONTENT_LENGTH));
        }
    }
}

#[test]
fn damage_cannot_be_trimmed_into_an_offer() {
    for encoding in Encoding::ALL {
        for suffix in [b"\r".as_slice(), b"\n", b"\x0c", b";\x0bq=1", b",\x80"] {
            let value = [encoding.name().as_bytes(), suffix].concat();
            assert_eq!(preferred([value.as_slice()]), None, "{value:?}");
        }
    }
}

#[test]
fn revalidated_files_use_the_type_and_length_of_the_get() {
    for (kind, length, eligible) in [
        ("text/css", 512, true),
        ("text/css", 511, false),
        ("image/jpeg", 5000, false),
    ] {
        for accept in Encoding::ALL
            .map(Encoding::name)
            .into_iter()
            .chain(["identity"])
        {
            for condition in ["if-modified-since", "if-none-match"] {
                let parts = Request::get("/")
                    .header(ACCEPT_ENCODING, accept)
                    .header(condition, "*")
                    .body(())
                    .unwrap()
                    .into_parts()
                    .0;
                let offer = Offer::file(&parts, false).unwrap();
                let mut head = Head {
                    status: StatusCode::NOT_MODIFIED,
                    headers: HeaderMap::new(),
                    bytes: 0..0,
                    varies: file_varies(kind, length),
                };
                head.headers.insert(ETAG, HeaderValue::from_static(TAG.1));
                assert!(offer.prepare_file(&mut head).is_none());
                assert_eq!(head.headers.contains_key(VARY), eligible);
                assert_eq!(
                    head.headers[ETAG],
                    if eligible && accept != "identity" {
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
    for encoding in Encoding::ALL {
        let accept = ("accept-encoding", encoding.name());
        for fields in [
            &[TYPE, ("content-length", "+512")][..],
            &[TYPE, ("content-length", "512"), ("content-length", "1")],
            &[TYPE, ("content-length", "18446744073709551616")],
        ] {
            let (yes, headers) = answer(Method::GET, Version::HTTP_11, &[accept], 200, fields);
            assert!(!yes && !headers.contains_key(VARY), "{fields:?}");
        }
    }
}

#[test]
fn a_quoted_cache_parameter_is_not_a_directive() {
    for encoding in Encoding::ALL {
        let accept = ("accept-encoding", encoding.name());
        for (value, allowed) in [
            (r#"private="Cookie,no-transform,Other""#, true),
            (r#"private="Cookie,Other", no-transform"#, false),
            (r#"extension="one\",no-transform,two""#, true),
            (r#"extension="unterminated"#, false),
        ] {
            let (yes, _) = answer(
                Method::GET,
                Version::HTTP_11,
                &[accept],
                200,
                &[TYPE, ("cache-control", value)],
            );
            assert_eq!(yes, allowed, "{value}");
        }
    }
}

#[test]
fn an_application_answer_stays_as_it_is_for_a_visitor_who_only_takes_brotli() {
    let accept = [("accept-encoding", "br")];
    let (yes, headers) = answer(Method::GET, Version::HTTP_11, &accept, 200, &[TYPE, TAG]);
    assert!(!yes);
    assert_eq!(headers[ETAG], TAG.1);
}

#[test]
fn no_file_coding_is_refused_or_below_a_format_pitu_can_make() {
    for zstd in ["0", "0.5", "1"] {
        for br in ["0", "0.5", "1"] {
            for gzip in ["0", "0.5", "1"] {
                let line = format!("zstd;q={zstd}, br;q={br}, gzip;q={gzip}");
                let choices = weights([line.as_bytes()]).unwrap().siblings();
                let mut previous = "1";
                for coding in choices.into_iter().flatten() {
                    let q = match coding {
                        Sibling::Encoded(Encoding::Zstd) => zstd,
                        Sibling::Brotli => br,
                        Sibling::Encoded(Encoding::Gzip) => gzip,
                    };
                    assert!(q > "0" && q <= previous && q >= zstd && q >= gzip, "{line}");
                    previous = q;
                }
            }
        }
    }
}

#[test]
fn an_application_304_cannot_predict_a_compressed_length() {
    for encoding in Encoding::ALL {
        for (name, condition) in [
            ("if-none-match", TAG.1),
            ("if-none-match", WEAK),
            ("if-none-match", "*"),
            ("if-modified-since", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ] {
            let (_, headers) = answer(
                Method::GET,
                Version::HTTP_11,
                &[("accept-encoding", encoding.name()), (name, condition)],
                304,
                &[TAG, ("content-length", "4096")],
            );
            assert!(!headers.contains_key(CONTENT_LENGTH), "{condition}");
            assert_eq!(headers[ETAG], if condition == WEAK { WEAK } else { TAG.1 });
        }
    }
}

#[test]
fn a_plain_304_can_keep_the_length_of_the_application_get() {
    for accept in ["identity", "gzip;q=0", "br", "*;q=0"] {
        let (compress, headers) = answer(
            Method::GET,
            Version::HTTP_11,
            &[("accept-encoding", accept), ("if-none-match", TAG.1)],
            304,
            &[TAG, ("content-length", "4096")],
        );
        assert!(!compress);
        assert_eq!(headers[CONTENT_LENGTH], "4096");
        assert_eq!(headers[ETAG], TAG.1);
    }
}

#[test]
fn an_application_304_keeps_the_length_when_the_200_cannot_be_compressed() {
    let accept = ("accept-encoding", "gzip");
    let length = ("content-length", "4096");
    for fields in [
        &[length, ("signature-input", "sig1=(\"content-length\")")][..],
        &[length, ("cache-control", "private, no-transform")],
        &[length, ("cache-control", "extension=\"unterminated")],
        &[length, ("content-type", "image/png")],
        &[length, ("content-encoding", "br")],
        &[length, ("content-range", "bytes 0-4095/8192")],
        &[length, ("content-digest", "x")],
        &[length, ("x-accel-buffering", "no")],
        &[("content-length", "511")],
    ] {
        let mut full = fields.to_vec();
        if !fields.iter().any(|(name, _)| *name == "content-type") {
            full.push(TYPE);
        }
        let (compress, get) = answer(Method::GET, Version::HTTP_11, &[accept], 200, &full);
        assert!(!compress, "{fields:?}");
        for method in [Method::GET, Method::HEAD] {
            let (_, cached) = answer(
                method,
                Version::HTTP_11,
                &[accept, ("if-none-match", "*")],
                304,
                fields,
            );
            assert_eq!(
                cached.get(CONTENT_LENGTH),
                Some(&get[CONTENT_LENGTH]),
                "{fields:?}"
            );
        }
    }
}
