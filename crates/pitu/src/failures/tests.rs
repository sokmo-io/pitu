use std::sync::mpsc::{Receiver, channel};

use super::Reason::{Closed, Full, NoAnswer, NoFileForVisitors, NotListening};
use super::*;

#[path = "../../tests/reasons/mod.rs"]
mod reasons;

const SECOND: Duration = Duration::from_secs(1);
/// 26 December 2026.
const TIME: u64 = 1_798_254_845;

/// The reasons that happened, with their numbers.
fn counted(totals: &FailureTotals) -> Vec<(Reason, u64)> {
    totals.iter().filter(|(_, count)| *count > 0).collect()
}

fn text(lines: &[Line]) -> Vec<String> {
    let line = |line: &Line| line.to_string().split_once(' ').unwrap().1.to_owned();
    lines.iter().map(line).collect()
}

/// The second, the lines of single failures, and what a count says.
type Written = (u64, usize, Option<(u64, u64)>);

/// `(second, failures)` of one site, and what is written in which second. Somebody looks
/// each second.
fn written(failures: &[(u64, u64)], seconds: u64) -> Vec<Written> {
    let start = Instant::now();
    let mut ledger = Ledger::default();
    let mut written: Vec<Written> = Vec::new();
    for second in 0..=seconds {
        let now = start + SECOND * u32::try_from(second).unwrap();
        for &(_, count) in failures.iter().filter(|(at, _)| *at == second) {
            for _ in 0..count {
                ledger.note(Some("shop"), Closed, 8001, now, TIME + second);
            }
        }
        for line in ledger.take(now, TIME + second, false) {
            assert_eq!(line.time, TIME + second);
            match written.last_mut() {
                Some((at, count, None)) if *at == second && line.more.is_none() => *count += 1,
                _ => written.push((second, 1, line.more)),
            }
        }
    }
    assert!(ledger.entries.is_empty(), "something stays");
    written
}

#[test]
fn a_burst_writes_a_few_lines_and_then_a_count() {
    let each_second: Vec<_> = (0..150).map(|second| (second, 10)).collect();
    for (failures, expected) in [
        (&[][..], &[][..]),
        (&[(0, 1)], &[(0, 1, None)]),
        (&[(0, 3)], &[(0, 3, None)]),
        (&[(0, 4)], &[(0, 3, None), (60, 1, Some((1, 1)))]),
        (&[(0, 1_243)], &[(0, 3, None), (60, 1, Some((1_240, 1)))]),
        // Now and then is no burst.
        (&[(0, 1), (100, 1)], &[(0, 1, None), (100, 1, None)]),
        // The last second of the minute, and the first one after it.
        (&[(0, 3), (59, 1)], &[(0, 3, None), (60, 1, Some((1, 1)))]),
        (&[(0, 3), (61, 1)], &[(0, 3, None), (61, 1, None)]),
        // While it goes on, there is one line in a minute.
        (
            &each_second,
            &[
                (0, 3, None),
                (60, 1, Some((607, 1))),
                (120, 1, Some((600, 1))),
                (180, 1, Some((290, 1))),
            ],
        ),
        // A minute without a failure, and it is news again.
        (
            &[(0, 5), (130, 5)],
            &[
                (0, 3, None),
                (60, 1, Some((2, 1))),
                (130, 3, None),
                (190, 1, Some((2, 1))),
            ],
        ),
        // Also if the count came in that minute.
        (
            &[(0, 4), (70, 4)],
            &[
                (0, 3, None),
                (60, 1, Some((1, 1))),
                (70, 3, None),
                (130, 1, Some((1, 1))),
            ],
        ),
        // Three lines, and no quiet minute after the last of them.
        (
            &[(0, 1), (30, 1), (59, 1), (61, 3)],
            &[
                (0, 1, None),
                (30, 1, None),
                (59, 1, None),
                (120, 1, Some((3, 1))),
            ],
        ),
        // One second less is still the same burst.
        (
            &[(0, 4), (30, 1), (89, 1)],
            &[(0, 3, None), (60, 1, Some((2, 1))), (120, 1, Some((1, 1)))],
        ),
    ] {
        assert_eq!(written(failures, 400), expected, "{failures:?}");
    }
}

#[test]
fn an_application_that_comes_and_goes_every_second_obeys_the_same_limit() {
    let start = Instant::now();
    let mut ledger = Ledger::default();
    let failure = "Site shop: the application does not listen on port 8001 (502)";
    let recovery = "Site shop: the application on port 8001 answers again";
    for second in 0..60 {
        let now = start + SECOND * second;
        let time = TIME + u64::from(second);
        ledger.note(Some("shop"), NotListening, 8001, now, time);
        ledger.record((Some("shop".into()), Event::Answered, 8001), now, time);
        let lines = text(&ledger.take(now, time, false));
        if second < 3 {
            assert_eq!(lines, [failure, recovery]);
        } else {
            assert!(lines.is_empty(), "{second}: {lines:?}");
        }
    }
    assert_eq!(
        text(&ledger.take(start + MINUTE, TIME + 60, false)),
        [
            format!("{failure}, and 57 more in the last minute"),
            format!("{recovery}, and 57 more in the last minute"),
        ]
    );
}

#[test]
fn each_site_and_each_reason_has_its_own_lines() {
    let now = Instant::now();
    let mut ledger = Ledger::default();
    for _ in 0..100 {
        for site in ["blog", "shop"] {
            for reason in [NotListening, NoAnswer] {
                ledger.note(Some(site), reason, 8001, now, TIME);
            }
        }
        ledger.note(None, Full, 97, now, TIME);
        ledger.note(None, NoFileForVisitors, 0, now, TIME);
    }
    assert_eq!(ledger.take(now, TIME, false).len(), 5 * FEW + 1);
    assert_eq!(ledger.take(now, TIME, false), []);
    let end = text(&ledger.take(now, TIME, true));
    assert_eq!(
        end,
        [
            "No room for another connection or request: max_connections is 97, \
             and 97 more in the last minute",
            "Pitu cannot accept new connections now, because it has no file descriptor left, \
             again in the last minute",
            "Site blog: the application does not listen on port 8001 (502), \
             and 97 more in the last minute",
            "Site blog: the application on port 8001 did not answer in time (504), \
             and 97 more in the last minute",
            "Site shop: the application does not listen on port 8001 (502), \
             and 97 more in the last minute",
            "Site shop: the application on port 8001 did not answer in time (504), \
             and 97 more in the last minute",
        ]
    );
}

#[test]
fn a_count_names_the_port_that_failed_and_not_the_one_after_a_reload() {
    let now = Instant::now();
    let mut ledger = Ledger::default();
    for (port, count) in [(8001, 103), (8002, 1)] {
        for _ in 0..count {
            ledger.note(Some("shop"), NotListening, port, now, TIME);
        }
    }
    let on = |port| format!("Site shop: the application does not listen on port {port} (502)");
    let (old, new) = (on(8001), on(8002));
    let count = format!("{old}, and 100 more in the last minute");
    let lines = text(&ledger.take(now, TIME, true));
    assert_eq!(lines, [&old[..], &old, &old, &count, &new]);
}

/// Nobody takes the lines for ten minutes.
#[test]
fn a_disk_that_takes_nothing_makes_the_ledger_no_larger() {
    let start = Instant::now();
    let mut ledger = Ledger::default();
    for second in 0..600 {
        for _ in 0..100 {
            let now = start + SECOND * second;
            let time = TIME + u64::from(second);
            let has_line = ledger.note(Some("shop"), Closed, 8001, now, time);
            assert_eq!(has_line, time == TIME && has_line);
        }
    }
    assert_eq!(ledger.entries.len(), 1);
    let entry = ledger.entries.values().next().unwrap();
    assert_eq!(entry.times.len(), FEW);
    let lines = ledger.take(start + SECOND * 600, TIME + 600, false);
    assert_eq!(lines.len(), FEW + 1);
    let last = text(&lines).pop().unwrap();
    assert!(
        last.ends_with(", and 59,997 more in the last 10 minutes"),
        "{last}"
    );
}

#[test]
fn a_count_that_comes_late_says_how_far_back_it_goes() {
    for (seconds, expected) in [
        (60, "minute"),
        (61, "2 minutes"),
        (115, "2 minutes"),
        (120, "2 minutes"),
        (121, "3 minutes"),
    ] {
        let start = Instant::now();
        let mut ledger = Ledger::default();
        for _ in 0..=FEW {
            ledger.note(Some("shop"), Closed, 8001, start, TIME);
        }
        let lines = text(&ledger.take(start + SECOND * seconds, TIME, false));
        let end = format!(", and 1 more in the last {expected}");
        assert!(lines[FEW].ends_with(&end), "{seconds}: {lines:?}");
    }
}

#[tokio::test]
async fn whoever_says_something_once_hears_whether_the_log_keeps_it() {
    let (writer, allow, lines) = held();
    let failures = writer.failures();
    assert!(failures.keeps("first", Reason::Exposed));
    for number in 1..MOST_KINDS {
        failures.note(Some(&format!("s{number}")), Closed, 8001);
    }
    assert!(!failures.keeps("shop", Reason::Exposed), "there is no room");
    assert!(
        failures.keeps("first", Reason::Exposed),
        "it is still there"
    );
    drop(allow);
    writer.finish().await;
    let lines: Vec<_> = lines.iter().collect();
    let of = |site: &str| lines.iter().filter(|line| line.contains(site)).count();
    assert_eq!((of("Site shop:"), of("More requests failed")), (0, 1));
}

/// Nobody takes the lines, and each reload has other sites.
#[test]
fn sites_that_come_and_go_make_the_ledger_no_larger() {
    let now = Instant::now();
    let mut ledger = Ledger::default();
    for number in 0..MOST_KINDS + 500 {
        for _ in 0..2 {
            ledger.note(Some(&format!("s{number}")), Closed, 8001, now, TIME);
        }
    }
    assert_eq!(ledger.entries.len(), MOST_KINDS + 1);
    // Those that are there go on.
    ledger.note(Some("s7"), Closed, 8001, now, TIME);
    let lines = text(&ledger.take(now, TIME, true));
    let of_seven = lines.iter().filter(|line| line.starts_with("Site s7:"));
    assert_eq!(of_seven.count(), 3);
    let others: Vec<_> = lines.iter().filter(|l| !l.starts_with("Site ")).collect();
    let other = "More requests failed than the log can tell apart";
    assert_eq!(
        others,
        [other, &format!("{other}, and 999 more in the last minute")]
    );
    // The numbers say the same as the lines.
    let of_sites = 2 * MOST_KINDS as u64 + 1;
    assert_eq!(
        counted(&ledger.counts.totals()),
        [(Closed, of_sites), (Reason::Others, 1_000)]
    );
    // There is room again.
    ledger.note(Some("new"), Closed, 8001, now, TIME);
    assert!(text(&ledger.take(now, TIME, false))[0].starts_with("Site new:"));
}

#[test]
fn a_recovery_retries_only_if_the_ledger_could_not_keep_it() {
    let config = "[[sites]]\nid = 'shop'\nhost = 'example.com'\nport = 8001\n";
    let back = "Site shop: the application on port 8001 answers again";
    for (previous, expected, later) in [
        (0, &[][..], &[back][..]),
        (1, &[None, None], &[]),
        (FEW, &[None, None, None, Some(1)], &[]),
    ] {
        let live = Live::new(crate::config::Config::parse(config).unwrap()).unwrap();
        let failures = Failures::default();
        let answer = || failures.answered(&live, "shop", 8001);
        for _ in 0..previous {
            failures.failed(&live, "shop", 8001, NotListening);
            answer();
        }
        failures.failed(&live, "shop", 8001, NotListening);
        let used = failures.state().ledger.entries.len();
        for number in used..MOST_KINDS {
            failures.note(Some(&format!("s{number}")), Closed, 8001);
        }
        answer();
        let now = Instant::now() + MINUTE;
        let first = failures.state().ledger.take(now, TIME, false);
        let recoveries: Vec<_> = first
            .iter()
            .filter(|line| line.event == Event::Answered)
            .map(|line| line.more.map(|(count, _)| count))
            .collect();
        assert_eq!(recoveries, expected, "{previous} previous recoveries");
        answer();
        answer();
        let lines = failures.state().ledger.take(now, TIME, true);
        assert_eq!(text(&lines), later, "{previous} previous recoveries");
    }
}

/// They are tries of Pitu and no requests, and say what is wrong.
#[test]
fn a_full_ledger_still_says_that_nobody_can_be_accepted() {
    let now = Instant::now();
    for reason in [NoFileForVisitors, Reason::NoVisitors] {
        let mut ledger = Ledger::default();
        for number in 0..MOST_KINDS {
            ledger.note(Some(&format!("s{number}")), Closed, 8001, now, TIME);
        }
        for _ in 0..5 {
            ledger.note(None, reason, 0, now, TIME);
        }
        let mut lines = ledger.take(now, TIME, true);
        lines.retain(|line| line.site.is_none());
        let found: Vec<_> = lines.iter().map(|line| (line.event, line.more)).collect();
        assert_eq!(
            found,
            [
                (Event::Failed(reason), None),
                (Event::Failed(reason), Some((4, 1)))
            ]
        );
        let tries = [(Closed, MOST_KINDS as u64), (reason, 5)];
        assert_eq!(counted(&ledger.counts.totals()), tries);
    }
}

/// Many sites failed together, and all of them work again.
#[test]
fn a_burst_that_is_over_leaves_its_place_with_its_count() {
    let start = Instant::now();
    for (last, stays) in [(0, false), (1, true), (59, true)] {
        let mut ledger = Ledger::default();
        for number in 0..MOST_KINDS {
            let site = format!("s{number}");
            for _ in 0..FEW {
                ledger.note(Some(&site), Closed, 8001, start, TIME);
            }
            ledger.note(Some(&site), Closed, 8001, start + SECOND * last, TIME);
        }
        let lines = ledger.take(start + MINUTE, TIME, false);
        assert_eq!(lines.len(), MOST_KINDS * (FEW + 1));
        assert_eq!(ledger.entries.is_empty(), !stays, "{last}");
        ledger.note(Some("new"), Closed, 8001, start + SECOND * 61, TIME);
        let lines = text(&ledger.take(start + SECOND * 61, TIME, false));
        assert_eq!(lines[0].starts_with("Site new:"), !stays, "{lines:?}");
    }
}

/// A mistake in the configuration can quote a value as long as the file.
#[test]
fn a_long_message_keeps_its_beginning() {
    let place = "/etc/pitu.toml:3: ";
    for (value, kept) in [
        ("a".repeat(MOST_TEXT - place.len()), None),
        ("a".repeat(MOST_TEXT - place.len() + 1), Some(MOST_TEXT)),
        ("a".repeat(1 << 20), Some(MOST_TEXT)),
        // Two bytes each, so that the limit is between two of them, or inside of one.
        ("\u{e9}".repeat(MOST_TEXT), Some(MOST_TEXT)),
        (
            format!("a{}", "\u{e9}".repeat(MOST_TEXT)),
            Some(MOST_TEXT - 1),
        ),
    ] {
        let failures = Failures::default();
        let message = format!("{place}{value}");
        failures.say(message.clone());
        let state = failures.state();
        let found = &state.messages[0];
        let expected = kept.map_or(message.clone(), |kept| format!("{}...", &message[..kept]));
        assert!(*found == expected, "{} bytes for {kept:?}", found.len());
        // Nor does it keep the memory of the rest.
        assert!(found.capacity() < 2 * MOST_TEXT, "{}", found.capacity());
    }
}

/// Each of them is the first one after a quiet time.
#[test]
fn a_disk_that_takes_nothing_gets_no_more_than_a_few_lines_later() {
    let start = Instant::now();
    let mut ledger = Ledger::default();
    for hour in 0..10 {
        ledger.note(Some("shop"), Closed, 8001, start + MINUTE * 60 * hour, TIME);
    }
    let lines = text(&ledger.take(start + MINUTE * 600, TIME, false));
    assert_eq!(lines.len(), FEW + 1);
    assert!(
        lines[FEW].contains(", and 7 more in the last "),
        "{lines:?}"
    );
}

#[test]
fn somebody_looks_again_when_the_first_minute_ends() {
    let start = Instant::now();
    let mut ledger = Ledger::default();
    assert_eq!(ledger.next(), None);
    ledger.note(Some("b"), Closed, 1, start, TIME);
    ledger.note(Some("a"), Closed, 1, start + SECOND * 5, TIME + 5);
    assert_eq!(ledger.next(), Some(start + MINUTE));
    ledger.take(start + MINUTE, TIME + 60, false);
    assert_eq!(ledger.next(), Some(start + SECOND * 65));
    // A clock that stands behind the start of a minute ends nothing.
    ledger.take(start, TIME, false);
    assert_eq!(ledger.next(), Some(start + SECOND * 65));
}

#[test]
fn each_reason_is_one_line_that_says_what_the_visitor_got() {
    let mut seen = Vec::new();
    for reason in Reason::ALL {
        for site in [None, Some("shop"), Some("a\r\nb\u{2028}c\u{1b}[31m\0")] {
            for more in [None, Some((1_234_567, 1)), Some((1_234_567, 2))] {
                let line = Line {
                    time: TIME,
                    order: 0,
                    site: site.map(Into::into),
                    event: Event::Failed(reason),
                    number: 8001,
                    more,
                };
                let line = line.to_string();
                assert!(line.starts_with("2026-12-26T03:14:05Z "), "{line}");
                let is_plain = |c: char| c == ' ' || c.is_ascii_graphic();
                assert!(line.chars().all(is_plain), "{line:?}");
                let status = reason
                    .status()
                    .map(|status| format!("({})", status.as_str()));
                assert!(status.is_none_or(|status| line.contains(&status)), "{line}");
                assert!(!seen.contains(&line), "{line}");
                seen.push(line);
            }
        }
    }
}

#[test]
fn each_reason_has_one_line_and_one_number_of_its_own() {
    // A reason that is not in its place would have no number.
    assert!(Reason::ALL.windows(2).all(|pair| pair[0] < pair[1]));
    let mut labels = Vec::new();
    for reason in Reason::ALL {
        for number in [0, 1, 8001] {
            let failures = Failures::default();
            failures.note(Some("shop"), reason, number);
            assert_eq!(counted(&failures.totals()), [(reason, 1)]);
            let lines = last_lines(&failures);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(reasons::counted(&lines[0]), Some((reason.label(), 1)));
        }
        let label = reason.label();
        assert!(label.bytes().all(|b| b == b'_' || b.is_ascii_lowercase()));
        assert!(!labels.contains(&label), "{label} is there twice");
        labels.push(label);
    }
}

#[test]
fn an_application_that_answers_again_is_no_failure() {
    let config = "[[sites]]\nid = 'shop'\nhost = 'example.com'\nport = 8001\n";
    let live = Live::new(crate::config::Config::parse(config).unwrap()).unwrap();
    let failures = Failures::default();
    for _ in 0..5 {
        failures.failed(&live, "shop", 8001, NotListening);
        failures.answered(&live, "shop", 8001);
    }
    assert_eq!(counted(&failures.totals()), [(NotListening, 5)]);
}

#[test]
fn a_line_as_a_person_reads_it() {
    let line = |site: Option<&str>, reason, number, more| {
        let site = site.map(Into::into);
        let time = TIME;
        Line {
            time,
            order: 0,
            site,
            event: Event::Failed(reason),
            number,
            more,
        }
        .to_string()
    };
    assert_eq!(
        line(Some("shop"), NotListening, 8001, Some((1_240, 1))),
        "2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502), \
         and 1,240 more in the last minute"
    );
    assert_eq!(
        line(None, NoFileForVisitors, 0, None),
        "2026-12-26T03:14:05Z Pitu cannot accept new connections now, \
         because it has no file descriptor left"
    );
    for (number, expected) in [(0, "0"), (999, "999"), (1_000, "1,000")] {
        assert_eq!(grouped(number), expected);
    }
    assert_eq!(grouped(u64::MAX), "18,446,744,073,709,551,615");
}

#[test]
fn errors_of_the_system_have_their_reason() {
    let numbered = io::Error::from_raw_os_error;
    for (error, dial, once, stays) in [
        (
            ErrorKind::ConnectionRefused.into(),
            Reason::NotListening,
            None,
            Some(Reason::NoVisitors),
        ),
        (
            ErrorKind::AddrNotAvailable.into(),
            Reason::NoLocalPort,
            None,
            Some(Reason::NoVisitors),
        ),
        (
            ErrorKind::TimedOut.into(),
            Reason::NotAccepted,
            None,
            Some(Reason::NoVisitors),
        ),
        // The visitor left before anybody took the connection, however often that is.
        (
            ErrorKind::ConnectionAborted.into(),
            Reason::Unreachable,
            None,
            None,
        ),
        (
            ErrorKind::ConnectionReset.into(),
            Reason::Unreachable,
            None,
            None,
        ),
        (
            numbered(23),
            Reason::NoFile,
            Some(NoFileForVisitors),
            Some(NoFileForVisitors),
        ),
        (
            numbered(24),
            Reason::NoFile,
            Some(NoFileForVisitors),
            Some(NoFileForVisitors),
        ),
    ] {
        assert_eq!(Reason::of_dial(&error), dial, "{error}");
        assert_eq!(Reason::of_accept(&error, false), once, "{error}");
        assert_eq!(Reason::of_accept(&error, true), stays, "{error}");
    }
}

/// A writer whose disk takes a line only when the test says so.
fn held() -> (Writer, std::sync::mpsc::Sender<()>, Receiver<String>) {
    let (allow, allowed) = channel();
    let (written, lines) = channel();
    let writer = Writer::start(move |line| {
        let _ = allowed.recv();
        let _ = written.send(line.to_owned());
    });
    (writer.unwrap(), allow, lines)
}

#[tokio::test]
async fn a_disk_that_takes_nothing_holds_up_no_request_and_no_end() {
    let (writer, allow, lines) = held();
    let failures = writer.failures();
    let start = Instant::now();
    // The writer waits for the disk with the first line.
    for _ in 0..100_000 {
        failures.note(Some("shop"), Closed, 8001);
    }
    assert_eq!(failures.state().ledger.entries.len(), 1);
    assert_eq!(counted(&failures.totals()), [(Closed, 100_000)]);
    writer.finish().await;
    assert!(start.elapsed() < SECOND * 20, "{:?}", start.elapsed());
    assert!(lines.try_recv().is_err());
    // The disk is back, and nothing is lost.
    drop(allow);
    let lines: Vec<_> = lines.iter().collect();
    assert_eq!(lines.len(), FEW + 1);
    assert!(lines[FEW].contains("and 99,997 more"), "{lines:?}");
}

/// Let the writer wait for the disk with a first message. Otherwise it could take some of
/// the others while they are added.
fn say_the_first(failures: &Failures) {
    failures.say("0".to_owned());
    let start = Instant::now();
    while !failures.state().messages.is_empty() {
        assert!(start.elapsed() < SECOND * 20, "nobody takes the first one");
        std::thread::yield_now();
    }
}

fn missing(line: &str, expected: &str) {
    let Some((time, message)) = line.split_once(' ') else {
        panic!("expected {expected}, got {line}");
    };
    let shape = time.replace(|c: char| c.is_ascii_digit(), "0");
    assert_eq!(shape, "0000-00-00T00:00:00Z");
    assert_eq!(
        message,
        format!("{expected} because too many were waiting.")
    );
}

#[tokio::test]
async fn a_disk_that_takes_lines_again_hears_of_each_gap_once() {
    let (writer, allow, lines) = held();
    let failures = writer.failures();
    say_the_first(&failures);
    for _ in 0..MOST_MESSAGES + 2 {
        failures.say("before");
    }
    let next = || lines.recv_timeout(SECOND * 20).unwrap();
    allow.send(()).unwrap();
    allow.send(()).unwrap();
    assert_eq!(next(), "0");
    assert_eq!(next(), "before");
    // The writer has taken the first full queue and cannot take the next one yet.
    for _ in 0..MOST_MESSAGES + 3 {
        failures.say("between");
    }
    drop(allow);
    for _ in 1..MOST_MESSAGES {
        assert_eq!(next(), "before");
    }
    missing(&next(), "2 log messages are missing");
    assert_eq!(next(), "between");
    failures.say("after");
    for _ in 1..MOST_MESSAGES {
        assert_eq!(next(), "between");
    }
    missing(&next(), "3 log messages are missing");
    assert_eq!(next(), "after");
    writer.finish().await;
    assert_eq!(
        lines.recv_timeout(SECOND * 20),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(failures.messages_lost(), 5);
}

fn last_lines(failures: &Failures) -> Vec<String> {
    failures.end();
    let (send, receive) = channel();
    failures.write(|line| send.send(line.to_owned()).unwrap());
    receive.try_iter().collect()
}

#[test]
fn the_end_reports_even_one_missing_message() {
    let failures = Failures::default();
    for _ in 0..=MOST_MESSAGES {
        failures.say("before");
    }
    let lines = last_lines(&failures);
    assert_eq!(lines.len(), MOST_MESSAGES + 1);
    missing(&lines[MOST_MESSAGES], "1 log message is missing");
    assert_eq!(failures.messages_lost(), 1);
}

#[test]
fn a_gap_counts_php_and_the_server_together_at_the_first_missing_line() {
    let failures = Failures::default();
    for _ in 1..MOST_QUOTED {
        failures.say("before");
    }
    failures.quote("shop", "last\none\r\n  \n\ntwo\nthree");
    for _ in MOST_QUOTED..MOST_MESSAGES {
        failures.say("after");
    }
    failures.say("lost");
    failures.quote("shop", "also lost");
    let lines = last_lines(&failures);
    assert_eq!(lines.len(), MOST_MESSAGES + 1);
    assert!(lines[MOST_QUOTED - 1].ends_with("Site shop: PHP wrote: last"));
    missing(&lines[MOST_QUOTED], "5 log messages are missing");
    assert!(lines[MOST_QUOTED + 1..].iter().all(|line| line == "after"));
    assert_eq!(failures.messages_lost(), 5);
}

#[test]
fn a_full_queue_with_nothing_missing_needs_no_extra_line() {
    let failures = Failures::default();
    failures.quote("shop", &"kept\n".repeat(MOST_QUOTED));
    for _ in MOST_QUOTED..MOST_MESSAGES {
        failures.say("server");
    }
    for _ in 0..=FEW {
        failures.note(None, Closed, 8001);
    }
    let lines = last_lines(&failures);
    assert_eq!(lines.len(), MOST_MESSAGES + FEW + 1);
    assert!(lines.iter().all(|line| !line.contains("missing")));
    assert_eq!(failures.messages_lost(), 0);
}

#[tokio::test]
async fn messages_keep_their_order_and_wait_in_a_list_that_ends() {
    let (writer, allow, lines) = held();
    let failures = writer.failures();
    say_the_first(&failures);
    for number in 1..=2 * MOST_MESSAGES {
        failures.say(number.to_string());
    }
    assert_eq!(failures.state().messages.len(), MOST_MESSAGES);
    drop(allow);
    writer.finish().await;
    // The end waits only a moment for a slow disk, and the writer goes on after that.
    let written = std::iter::from_fn(|| lines.recv_timeout(SECOND * 20).ok());
    let mut written: Vec<_> = written.collect();
    assert_eq!(written.len(), MOST_MESSAGES + 2);
    missing(&written.pop().unwrap(), "1,000 log messages are missing");
    let written: Vec<usize> = written.iter().map(|line| line.parse().unwrap()).collect();
    assert_eq!(written, Vec::from_iter(0..=MOST_MESSAGES));
}

#[tokio::test]
async fn a_site_that_writes_a_lot_pushes_out_no_message_of_the_server() {
    let (writer, allow, lines) = held();
    let failures = writer.failures();
    say_the_first(&failures);
    failures.quote(
        "shop",
        "PHP message: App\\Shop: \"no\u{e9}l\" \u{1b}[31m\u{2028}.\r\n\n  b",
    );
    for _ in 0..MOST_MESSAGES {
        failures.quote("shop", "x\ny\nz");
    }
    assert_eq!(failures.state().messages.len(), MOST_QUOTED);
    failures.say("the server".to_owned());
    drop(allow);
    writer.finish().await;
    let lines = std::iter::from_fn(|| lines.recv_timeout(SECOND * 20).ok());
    let lines: Vec<_> = lines.collect();
    assert_eq!(lines.len(), 1 + MOST_QUOTED + 2);
    missing(&lines[1 + MOST_QUOTED], "2,502 log messages are missing");
    for (line, end) in [
        (
            &lines[1],
            "Site shop: PHP wrote: App\\Shop: \"no\u{e9}l\" \\u{1b}[31m\\u{2028}.",
        ),
        (&lines[2], "Site shop: PHP wrote:   b"),
        (&lines[2 + MOST_QUOTED], "the server"),
    ] {
        assert!(line.ends_with(end), "{line}");
    }
}

/// Another writer can take the last place while a line of PHP is put together.
#[test]
fn a_line_that_loses_its_place_late_counts_the_rest_of_its_text() {
    let failures = Failures::default();
    for number in 0..MOST_QUOTED {
        failures.say(format!("{number}"));
    }
    assert!(!failures.enqueue("Site shop: PHP wrote: a".into(), MOST_QUOTED, 3));
    failures.end();
    let (send, receive) = channel();
    failures.write(|line| send.send(line.to_owned()).unwrap());
    let lines: Vec<_> = receive.try_iter().collect();
    assert_eq!(lines.len(), MOST_QUOTED + 1);
    missing(&lines[MOST_QUOTED], "3 log messages are missing");
}

#[test]
fn php_has_no_port_in_any_line() {
    for reason in Reason::ALL {
        let line = Line {
            time: TIME,
            order: 0,
            site: Some("shop".into()),
            event: Event::Failed(reason),
            number: 0,
            more: None,
        };
        let line = line.to_string();
        let is_of_app = line.contains("the application on port");
        assert!(!is_of_app && !line.contains("  "), "{line}");
    }
}

#[test]
fn a_slow_writer_keeps_the_order_of_failures_and_answers_in_one_second() {
    let failures = Failures::default();
    let now = Instant::now();
    for _ in 0..2 {
        let mut state = failures.state();
        state
            .ledger
            .note(Some("shop"), NotListening, 8001, now, TIME);
        state
            .ledger
            .record((Some("shop".into()), Event::Answered, 8001), now, TIME);
    }
    failures.end();
    let (send, receive) = channel();
    failures.write(|line| send.send(line.to_owned()).unwrap());
    let lines: Vec<_> = receive.try_iter().collect();
    let failed =
        "2026-12-26T03:14:05Z Site shop: the application does not listen on port 8001 (502)";
    let back = "2026-12-26T03:14:05Z Site shop: the application on port 8001 answers again";
    assert_eq!(lines, [failed, back, failed, back]);
}

/// The ledger has them in the order of the sites.
#[tokio::test]
async fn lines_are_written_in_the_order_of_their_time() {
    let (writer, allow, lines) = held();
    for (site, time) in [("shop", TIME), ("blog", TIME + 1), ("app", TIME + 2)] {
        let failures = writer.failures();
        let mut state = failures.state();
        state
            .ledger
            .note(Some(site), Closed, 8001, Instant::now(), time);
    }
    drop(allow);
    writer.finish().await;
    let lines: Vec<_> = lines.try_iter().collect();
    let sites = lines.iter().map(|line| line.split(' ').nth(2).unwrap());
    assert_eq!(sites.collect::<Vec<_>>(), ["shop:", "blog:", "app:"]);
}

#[tokio::test]
async fn the_end_writes_what_was_only_counted() {
    let (writer, allow, lines) = held();
    drop(allow);
    for _ in 0..5 {
        writer.failures().note(Some("shop"), Closed, 8001);
    }
    writer.finish().await;
    let lines: Vec<_> = lines.try_iter().collect();
    assert_eq!(lines.len(), FEW + 1);
    assert!(
        lines[FEW].ends_with(", and 2 more in the last minute"),
        "{lines:?}"
    );
}
