//! What a list of fields has to be to make a request.

use http::{HeaderValue, Method, Version, header};
use pitu_http::Refusal;
use pitu_http::fields::request::{Gather, Head, MOST_HEADERS, check_trailer};

type Fields<'a> = &'a [(&'a str, &'a str)];
type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, Result<(), Refusal>);

fn make(fields: Fields) -> Result<Head, Refusal> {
    let mut gather = Gather::default();
    for (name, value) in fields {
        gather.add(name.as_bytes(), value.as_bytes(), false);
    }
    gather.finish(Version::HTTP_2)
}

const GET: [(&str, &str); 4] = [
    (":method", "GET"),
    (":scheme", "https"),
    (":authority", "example.com"),
    (":path", "/a?b"),
];

/// A usual request with these fields behind it.
fn with(fields: Fields) -> Result<Head, Refusal> {
    make(&[&GET[..], fields].concat())
}

#[test]
fn a_usual_request() {
    let head = with(&[("accept", "*/*"), ("x-two", "1"), ("x-two", "\u{e9} 2")]).unwrap();
    let request = head.request;
    assert_eq!(request.method(), Method::GET);
    assert_eq!(request.uri(), "https://example.com/a?b");
    assert_eq!(request.version(), Version::HTTP_2);
    let two = request.headers().get_all("x-two").iter();
    let two: Vec<_> = two.map(HeaderValue::as_bytes).collect();
    assert_eq!(two, [&b"1"[..], "\u{e9} 2".as_bytes()]);
    assert_eq!(request.headers().len(), 3);
    assert_eq!((head.length, head.expects_continue), (None, false));
}

/// RFC 9113, section 8.3.
#[expect(clippy::too_many_lines, reason = "one list of cases")]
#[test]
fn the_fields_of_the_first_line() {
    let [method, scheme, authority, path] = GET;
    let pseudo = Err(Refusal::Pseudo);
    let target = Err(Refusal::Target);
    let fine = Ok(());
    let long = "M".repeat(33);
    let cases: Vec<Case<'_>> = vec![
        ("another order", vec![path, authority, scheme, method], fine),
        ("no authority", vec![method, scheme, path], fine),
        ("nothing", vec![], pseudo),
        ("no method", vec![scheme, authority, path], pseudo),
        ("no scheme", vec![method, authority, path], pseudo),
        ("no path", vec![method, scheme, authority], pseudo),
        ("two methods", vec![method, method, scheme, path], pseudo),
        ("two schemes", vec![method, scheme, scheme, path], pseudo),
        ("two paths", vec![method, scheme, path, path], pseudo),
        (
            "two hosts",
            vec![method, scheme, authority, authority, path],
            pseudo,
        ),
        (
            "one after a header",
            vec![method, scheme, ("a", "b"), path],
            pseudo,
        ),
        (
            "one after a cookie",
            vec![method, scheme, ("cookie", "b"), path],
            pseudo,
        ),
        (
            "one of an answer",
            vec![method, scheme, path, (":status", "200")],
            pseudo,
        ),
        (
            "a tunnel, which nobody offered",
            vec![method, scheme, path, (":protocol", "websocket")],
            pseudo,
        ),
        (
            "a name of nothing",
            vec![method, scheme, path, (":", "")],
            pseudo,
        ),
        ("capitals", vec![(":Method", "GET"), scheme, path], pseudo),
        (
            "an empty method",
            vec![(":method", ""), scheme, path],
            pseudo,
        ),
        (
            "a method with a space",
            vec![(":method", "G T"), scheme, path],
            pseudo,
        ),
        (
            "a long method",
            vec![(":method", &long), scheme, path],
            Err(Refusal::Method),
        ),
        ("an empty path", vec![method, scheme, (":path", "")], target),
        (
            "a path without /",
            vec![method, scheme, (":path", "a")],
            target,
        ),
        (
            "a full URL",
            vec![method, scheme, (":path", "http://a/")],
            target,
        ),
        (
            "a fragment",
            vec![method, scheme, (":path", "/a#b")],
            target,
        ),
        ("a space", vec![method, scheme, (":path", "/a b")], target),
        (
            "a line end",
            vec![method, scheme, (":path", "/a\r\nb")],
            target,
        ),
        ("* with GET", vec![method, scheme, (":path", "*")], target),
        (
            "* with OPTIONS",
            vec![(":method", "OPTIONS"), scheme, authority, (":path", "*")],
            fine,
        ),
        (
            "an empty scheme",
            vec![method, (":scheme", ""), path],
            target,
        ),
        (
            "another scheme",
            vec![method, (":scheme", "ftp"), authority, path],
            fine,
        ),
        (
            "another scheme without an authority",
            vec![method, (":scheme", "ftp"), path],
            target,
        ),
        (
            "http without an authority",
            vec![method, (":scheme", "http"), path],
            fine,
        ),
        (
            "a scheme with a space",
            vec![method, (":scheme", "ht tp"), path],
            target,
        ),
        (
            "an empty host",
            vec![method, scheme, (":authority", ""), path],
            target,
        ),
        (
            "a host with a path",
            vec![method, scheme, (":authority", "a/b"), path],
            target,
        ),
        (
            "CONNECT",
            vec![(":method", "CONNECT"), (":authority", "a:443")],
            fine,
        ),
        (
            "CONNECT without a port",
            vec![(":method", "CONNECT"), (":authority", "a")],
            target,
        ),
        ("CONNECT to nobody", vec![(":method", "CONNECT")], target),
        (
            "CONNECT with a path",
            vec![(":method", "CONNECT"), scheme, authority, path],
            pseudo,
        ),
    ];
    for (name, fields, expected) in cases {
        assert_eq!(make(&fields).map(drop), expected, "{name}");
    }
    let star = make(&[(":method", "OPTIONS"), scheme, authority, (":path", "*")]).unwrap();
    assert_eq!(star.request.uri().path(), "*");
}

/// RFC 9113, sections 8.2.1 and 8.2.2.
#[test]
fn the_other_headers() {
    let line = Err(Refusal::HeaderLine);
    let connection = Err(Refusal::ConnectionHeader);
    for (name, value, expected) in [
        ("accept", "", Ok(())),
        ("accept", "a\tb", Ok(())),
        ("Accept", "a", line),
        ("", "a", line),
        ("a b", "a", line),
        ("a:b", "a", line),
        ("a\0", "a", line),
        ("a", " b", line),
        ("a", "b\t", line),
        ("a", "b\r\nc: d", line),
        ("a", "b\nc", line),
        ("a", "\0", line),
        ("a", "\x7f", line),
        ("cookie", "a\r\nb", line),
        ("connection", "close", connection),
        ("keep-alive", "5", connection),
        ("proxy-connection", "close", connection),
        ("transfer-encoding", "chunked", connection),
        ("upgrade", "h2c", connection),
        ("te", "gzip", connection),
        ("te", "trailers, gzip", connection),
        ("te", "trailers", Ok(())),
    ] {
        assert_eq!(
            with(&[(name, value)]).map(drop),
            expected,
            "{name}: {value}"
        );
        let trailer = expected.map_err(|_| Refusal::Trailer);
        let checked = check_trailer(name.as_bytes(), value.as_bytes());
        assert_eq!(checked, trailer, "{name}: {value}");
    }
    assert_eq!(
        with(&[("te", "trailers"), ("te", "gzip")]).map(drop),
        connection
    );
    let pseudo = check_trailer(b":path", b"/");
    assert_eq!(pseudo, Err(Refusal::Trailer));
}

/// RFC 9113, section 8.2.1, with every byte. Pitu refuses more control characters than
/// it has to.
#[test]
fn every_byte_of_a_name_and_a_value() {
    let takes = |name: &[u8], value: &[u8]| {
        let mut gather = Gather::default();
        for (name, value) in GET {
            gather.add(name.as_bytes(), value.as_bytes(), false);
        }
        gather.add(name, value, false);
        let request = gather.finish(Version::HTTP_2).map(drop);
        let trailer = check_trailer(name, value);
        assert_eq!(request.is_ok(), trailer.is_ok(), "{name:?}: {value:?}");
        request.is_ok()
    };
    for byte in 0..=u8::MAX {
        let is_name =
            matches!(byte, b'a'..=b'z' | b'0'..=b'9') || b"!#$%&'*+-.^_`|~".contains(&byte);
        for name in [[byte, b'a', b'a'], [b'a', byte, b'a'], [b'a', b'a', byte]] {
            assert_eq!(takes(&name, b"a"), is_name, "name with {byte:#04x}");
        }
        let is_control = byte.is_ascii_control();
        let inside = byte == b'\t' || !is_control;
        assert_eq!(takes(b"a", &[b'a', byte, b'a']), inside, "{byte:#04x}");
        let outside = byte != b' ' && !is_control;
        for value in [&[byte, b'a'][..], &[b'a', byte], &[byte]] {
            assert_eq!(takes(b"a", value), outside, "{value:?}");
        }
    }
}

#[test]
fn the_length_of_the_body() {
    let length = "content-length";
    let refused = Err(Refusal::Length);
    for (fields, expected) in [
        (vec![], Ok(None)),
        (vec![(length, "0")], Ok(Some(0))),
        (vec![(length, "5"), (length, "5")], Ok(Some(5))),
        (vec![(length, "5"), (length, "6")], refused),
        (vec![(length, "5, 5")], refused),
        (vec![(length, "+5")], refused),
        (vec![(length, "9223372036854775808")], refused),
    ] {
        assert_eq!(
            with(&fields).map(|head| head.length),
            expected,
            "{fields:?}"
        );
    }
}

#[test]
fn a_cookie_in_parts_is_one_header() {
    let head = with(&[("cookie", "a=1"), ("accept", "*/*"), ("cookie", "b=2")]).unwrap();
    assert_eq!(head.request.headers()[header::COOKIE], "a=1; b=2");
    assert_eq!(head.request.headers().len(), 2);

    let one = with(&[("cookie", "a=1; b=2")]).unwrap();
    assert_eq!(one.request.headers()[header::COOKIE], "a=1; b=2");

    let names: Vec<_> = (0..MOST_HEADERS)
        .map(|number| format!("x-{number}"))
        .collect();
    let mut many: Vec<_> = names.iter().map(|name| (&name[..], "")).collect();
    assert!(with(&many).is_ok());
    many.push(("cookie", "a=1"));
    assert_eq!(with(&many).map(drop), Err(Refusal::TooManyHeaders));
    many.remove(0);
    many.extend([("cookie", "b=1"); 150]);
    assert!(with(&many).is_ok());
}

#[test]
fn a_secret_stays_one() {
    let mut gather = Gather::default();
    for (name, value) in GET {
        gather.add(name.as_bytes(), value.as_bytes(), false);
    }
    gather.add(b"authorization", b"a", true);
    gather.add(b"cookie", b"a", false);
    gather.add(b"cookie", b"b", true);
    gather.add(b"accept", b"a", false);
    let head = gather.finish(Version::HTTP_2).unwrap();
    let is_secret = |name: &str| head.request.headers()[name].is_sensitive();
    assert!(is_secret("authorization") && is_secret("cookie") && !is_secret("accept"));
}

/// One request leaves nothing behind for the next one, whatever happened to it.
#[test]
fn it_can_be_used_again() {
    let mut gather = Gather::default();
    for round in 0..6 {
        for (name, value) in GET {
            gather.add(name.as_bytes(), value.as_bytes(), false);
        }
        match round % 3 {
            0 => gather.add(b"Bad", b"", false),
            1 => gather.clear(),
            _ => {}
        }
        let expected = match round % 3 {
            0 => Err(Refusal::HeaderLine),
            1 => Err(Refusal::Pseudo),
            _ => Ok(0),
        };
        let head = gather.finish(Version::HTTP_2);
        assert_eq!(head.map(|head| head.request.headers().len()), expected);
    }
}
