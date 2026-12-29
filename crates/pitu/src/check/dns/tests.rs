use std::fmt::Write as _;
use std::fs;
use std::future::ready;

use super::*;
use crate::check::TIME_LIMIT;
use crate::check::tests::{file, names};
use crate::check::{Config, Locations, acme_names};

fn ip(address: &str) -> IpAddr {
    address.parse().unwrap()
}

fn absent(_: IpAddr) -> io::Result<()> {
    Err(io::ErrorKind::AddrNotAvailable.into())
}

fn one(name: &str) -> (Config, Locations) {
    file(
        name,
        "[acme]\n[[sites]]\nhost='shop.example.co.uk'\nport=8001",
    )
}

#[tokio::test(start_paused = true)]
async fn own_files_exclude_the_whole_site_from_name_advice_and_lookups() {
    let root = std::path::Path::new("../../target/check-dns-certs");
    fs::create_dir_all(root).unwrap();
    fs::write(root.join("manual.key"), "").unwrap();
    fs::write(root.join("other.crt"), "").unwrap();
    let path = root.join("config.toml");
    fs::write(
        &path,
        r#"[acme]
[[sites]]
id = "manual"
host = "shop.example.co.uk"
aliases = ["private.test", "www.example.co.uk"]
redirect_from = ["old.example.co.uk"]
port = 8001
[[sites]]
id = "other"
host = "other.test"
aliases = ["other.example.co.uk"]
port = 8002
[[sites]]
host = "auto.example.co.uk"
aliases = ["auto.test"]
port = 8003
"#,
    )
    .unwrap();
    let mut advice = Vec::new();
    let (config, locations) = Config::load_for_check(&path, |_, _| {}).unwrap();
    let folder = pitu::certificates::Folder::new(root.into()).unwrap();
    let eligible = acme_names(&config, &locations, Some(&folder), |at, _| {
        advice.push(at.line);
    });
    let mut asked = Vec::new();
    let mut report = Report::default();
    check(
        eligible,
        Format::Text,
        &mut report,
        Instant::now() + TIME_LIMIT,
        |name| {
            asked.push(name);
            ready(Ok(vec![]))
        },
        absent,
    )
    .await;
    assert_eq!(
        (advice, asked),
        (vec![15], vec!["auto.example.co.uk".to_owned()])
    );
    assert_eq!(report.diagnostics.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unsupported_family_is_not_local() {
    let (config, locations) = one("check-dns-family");
    let mut report = Report::default();
    check(
        names(&config, &locations),
        Format::Text,
        &mut report,
        Instant::now() + TIME_LIMIT,
        |_| ready(Ok(vec![ip("2001:db8::1")])),
        |_| Err(rustix::io::Errno::AFNOSUPPORT.into()),
    )
    .await;
    assert!(matches!(report.diagnostics[0].kind, Kind::DnsAddress));
    assert!(report.diagnostics[0].message.contains("2001:db8::1"));
}

#[tokio::test(start_paused = true)]
async fn addresses_unreachable_by_a_public_issuer_never_count_as_local() {
    let (config, locations) = one("check-dns-ranges");
    for address in [
        "127.0.0.1",
        "127.255.255.255",
        "::1",
        "0.0.0.0",
        "::",
        "169.254.1.1",
        "fe80::1",
        "febf::1",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "fc00::1",
        "fdff::1",
        "::ffff:127.0.0.1",
    ] {
        let mut report = Report::default();
        check(
            names(&config, &locations),
            Format::Text,
            &mut report,
            Instant::now() + TIME_LIMIT,
            |_| ready(Ok(vec![ip(address)])),
            |_| Ok(()),
        )
        .await;
        assert_eq!(report.diagnostics.len(), 1, "{address}");
        let item = &report.diagnostics[0];
        assert!(matches!(item.kind, Kind::DnsAddress));
        assert!(item.message.contains(address), "{}", item.message);
        assert!(item.message.contains("public issuer"), "{}", item.message);
        assert!(!item.message.contains("NAT"));
    }
}

#[tokio::test(start_paused = true)]
async fn an_expired_deadline_starts_no_work_and_gives_one_line() {
    let (config, locations) = file(
        "check-dns-past",
        "[acme]\n[[sites]]\nhost='shop.example.co.uk'\nport=8001\naliases=['www.example.co.uk']",
    );
    let mut report = Report::default();
    let mut starts = 0;
    check(
        names(&config, &locations),
        Format::Text,
        &mut report,
        Instant::now() - WAIT,
        |_| {
            starts += 1;
            ready(Ok(vec![]))
        },
        |_| unreachable!(),
    )
    .await;
    assert_eq!(starts, 0);
    assert_eq!(report.diagnostics.len(), 1);
    let line = &report.diagnostics[0].message;
    for part in [
        "2 names",
        "shop.example.co.uk",
        "www.example.co.uk",
        "in time",
    ] {
        assert!(line.contains(part), "{line}");
    }
}

#[tokio::test(start_paused = true)]
async fn text_puts_missing_records_first_and_groups_identical_findings() {
    let mut input =
        String::from("[acme]\n[[sites]]\nhost='cdn0.example.co.uk'\nport=8001\naliases=[\n");
    for i in 1..200 {
        writeln!(input, "'cdn{i}.example.co.uk',").unwrap();
    }
    input.push_str("'mixed.example.co.uk', 'missing.example.co.uk', 'absent.example.co.uk']");
    let (config, locations) = file("check-dns-group", &input);
    let mut report = Report::default();
    check(
        names(&config, &locations),
        Format::Text,
        &mut report,
        Instant::now() + TIME_LIMIT,
        |name| {
            let remote = ip("2001:db8::1");
            ready(Ok(match name.as_str() {
                "mixed.example.co.uk" => vec![remote, ip("192.0.2.1")],
                "missing.example.co.uk" | "absent.example.co.uk" => vec![],
                _ => vec![remote, remote],
            }))
        },
        |addr| if addr.is_ipv4() { Ok(()) } else { absent(addr) },
    )
    .await;
    report.order(Format::Text);
    let lines = &report.diagnostics;
    assert_eq!(lines.len(), 4);
    assert!(lines[0].message.contains("missing.example.co.uk"));
    assert!(lines[1].message.contains("absent.example.co.uk"));
    let cdn = &lines[2].message;
    for part in [
        "200 names",
        "cdn0.example.co.uk",
        "cdn4.example.co.uk",
        "NAT",
        "CDN",
        "port 80",
    ] {
        assert!(cdn.contains(part), "{cdn}");
    }
    assert_eq!(cdn.matches(".example.co.uk").count(), 5);
    assert!(lines[3].message.contains("mixed.example.co.uk"));
    assert!(!lines[3].message.contains("NAT"));
}

#[test]
fn missing_name_texts_on_macos_and_musl() {
    for reason in [
        "nodename nor servname provided, or not known",
        "Name does not resolve",
        "Name has no usable address",
    ] {
        let message = format!("failed to lookup address information: {reason}");
        assert!(negative(&io::Error::other(message.clone())));
        assert!(!negative(&io::Error::other(format!(
            "{message} (temporary)"
        ))));
    }
}

#[test]
fn take_at_most_64_answers_even_when_they_repeat() {
    let address = ip("192.0.2.1");
    let answers = std::iter::repeat(address);
    assert_eq!(
        collect_addresses(answers.clone().take(64)).unwrap(),
        vec![address; 64]
    );
    let mut too_many = answers.take(66);
    assert!(collect_addresses(&mut too_many).is_err());
    assert_eq!(too_many.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn json_keeps_separate_locations_for_identical_and_late_answers() {
    let (config, locations) = file(
        "check-dns-json",
        r#"[acme]
[[sites]]
host = "a.example.co.uk"
aliases = [
  "b.example.co.uk",
  "missing.example.co.uk",
  "slow.example.co.uk",
  "late.example.co.uk",
]
port = 8001
"#,
    );
    let mut report = Report::default();
    check(
        names(&config, &locations),
        Format::Json,
        &mut report,
        Instant::now() + TIME_LIMIT,
        |name| {
            ready(match name.as_str() {
                "missing.example.co.uk" => Ok(vec![]),
                "slow.example.co.uk" | "late.example.co.uk" => Err(io::ErrorKind::TimedOut.into()),
                _ => Ok(vec![ip("192.0.2.1")]),
            })
        },
        absent,
    )
    .await;
    let result = crate::check::tests::json(report, std::process::ExitCode::SUCCESS);
    assert_eq!(
        result["diagnostics"],
        serde_json::json!([
            {"kind":"dns_address","result":"advice","line":3,"column":8},
            {"kind":"dns_address","result":"advice","line":5,"column":3},
            {"kind":"dns_missing","result":"advice","line":6,"column":3},
            {"kind":"dns_unknown","result":"advice","line":7,"column":3},
            {"kind":"dns_unknown","result":"advice","line":8,"column":3}
        ])
    );
}

#[test]
fn private_ranges_do_not_include_the_neighbours() {
    for address in [
        "172.15.255.255",
        "172.32.0.0",
        "192.169.0.1",
        "169.253.255.255",
        "fbff::1",
        "fe00::1",
        "fe7f::1",
        "fec0::1",
    ] {
        assert!(
            compare(vec![ip(address)], |_| Ok(())).is_none(),
            "{address}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn timeouts_and_unstarted_names_share_one_line() {
    let mut report = Report::default();
    let names: Vec<_> = ["a", "b", "c", "d", "e", "f", "g"]
        .into_iter()
        .enumerate()
        .map(|(index, name)| {
            (
                name,
                Location {
                    line: index + 1,
                    column: 1,
                },
            )
        })
        .collect();
    check(
        names,
        Format::Text,
        &mut report,
        Instant::now() + TIME_LIMIT,
        |_| std::future::pending(),
        |_| unreachable!(),
    )
    .await;
    assert_eq!(report.diagnostics.len(), 1);
    let item = &report.diagnostics[0];
    assert_eq!(item.at.unwrap().line, 1);
    assert!(
        item.message.contains("7 names (a, b, c, d, e, …)"),
        "{}",
        item.message
    );
}
