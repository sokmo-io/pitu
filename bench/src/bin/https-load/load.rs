//! Load on a number of connections, and what it cost the server.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use pitu_bench::Error;
use tokio::task::spawn_local;
use tokio::time::{Instant, sleep, sleep_until};

use crate::Options;
use crate::client::{Client, Seen, connector};
use crate::machine::{Snapshot, memory, microseconds};

/// The unit that `bench/https/run.py` starts each server in.
const GROUP: &str = "/sys/fs/cgroup/system.slice/pitu-bench-web.service";
/// The connections open one after the other over this time.
const OPENING: Duration = Duration::from_millis(300);

/// What a request asks for: the path, the bytes of the answer and the upload, and
/// whether the length of the upload is announced.
///
/// `100` is an answer of 100 KB, `1close` one of 1 KB after which the application
/// closes its connection, `1up100` an upload of 100 KB with an answer of 1 KB, and
/// `1chunk100` the same without a length.
fn request(size: &str) -> Result<(String, usize, usize, bool), Error> {
    let chunked = size.split_once("chunk");
    let (answer, upload) = chunked
        .or_else(|| size.split_once("up"))
        .unwrap_or((size, "0"));
    let (answer, end) = match answer.strip_suffix("close") {
        Some(answer) => (answer, "k-close"),
        None => (answer, "k"),
    };
    let bytes = |text: &str| text.parse::<usize>().map(|kilobytes| kilobytes * 1024);
    let path = format!("/{answer}{end}");
    Ok((path, bytes(answer)?, bytes(upload)?, chunked.is_none()))
}

fn planned(rate: f64, seconds: f64) -> Result<Option<f64>, Error> {
    let target = rate * seconds;
    if !target.is_finite() {
        return Err("rate times the duration (for) must be finite".into());
    }
    Ok((rate > 0.0).then_some(target))
}

/// Print one line of JSON with the results.
pub async fn run(options: &Options) -> Result<(), Error> {
    let h2 = options.text("proto", "h1") == "h2";
    let (path, size, upload, announced) = request(options.text("size", "1"))?;
    let connections = options.number("c", 16.0)? as u32;
    let slots = options.number("m", 1.0)? as u32;
    let slots = if h2 { slots } else { 1 };
    let rate = options.number("rate", 0.0)?;
    let warm = Duration::from_secs_f64(options.number("warm", 2.0)?);
    let seconds = options.number("for", 8.0)?;
    let planned = planned(rate, seconds)?;
    let time = Duration::try_from_secs_f64(seconds)?;
    let group = options.text("group", GROUP);
    let clients = f64::from(connections * slots);
    let client = Rc::new(Client {
        address: options.text("to", "127.0.0.1:8443").to_owned(),
        h2,
        slots,
        path,
        size,
        upload,
        announced,
        interval: (rate > 0.0).then(|| Duration::from_secs_f64(clients / rate)),
        tls: connector(h2)?,
        seen: RefCell::new(Seen::default()),
    });

    let start = Instant::now();
    let interval = client.interval.unwrap_or_default() / slots;
    for index in 0..connections {
        let client = Rc::clone(&client);
        spawn_local(async move {
            let opening = start + OPENING * index / connections;
            sleep_until(opening).await;
            // With a rate, the requests of all connections are spread evenly.
            client
                .run(start + OPENING + interval * index / connections)
                .await;
        });
    }
    sleep_until(start + warm).await;
    let negotiated = client.seen.take().negotiated;
    client.seen.replace(Seen {
        recording: true,
        negotiated,
        ..Seen::default()
    });
    let before = Snapshot::now(group);
    sleep(time).await;
    let usage = Snapshot::now(group).since(&before);
    let line = report(&client.seen.borrow(), &usage, memory(group), planned)?;
    println!("{line}");
    Ok(())
}

fn report(
    seen: &Seen,
    usage: &crate::machine::Usage,
    memory: f64,
    planned: Option<f64>,
) -> Result<String, Error> {
    let requests = seen.complete as f64;
    let each = |time: f64| time / requests.max(1.0);
    let [all, user, system] = usage.server.map(each);
    let [server, load, ..] = usage.cores[..] else {
        return Err("the comparison needs two processors".into());
    };
    let planned = planned.map_or_else(|| "null".to_owned(), |n| format!("{n:.0}"));
    let reasons = |counts: &std::collections::BTreeMap<String, u64>| {
        counts
            .iter()
            .map(|(why, n)| format!("{why:?}:{n}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    Ok(format!(
        "{{\"rps\":{:.0},\"p50\":{},\"p99\":{},\"p999\":{},\
         \"web_us\":{all:.2},\"user_us\":{user:.2},\"system_us\":{system:.2},\
         \"core_us\":{:.2},\"soft_us\":{:.2},\"core_busy\":{:.1},\"core_steal\":{:.1},\
         \"load_busy\":{:.1},\"load_steal\":{:.1},\"mem\":{memory:.1},\"done\":{},\
         \"planned\":{planned},\"sent\":{},\"answered\":{},\"open\":{},\
         \"connection_errors\":{{{}}},\"failed\":{},\"retried\":{},\"reopened\":{},\"reasons\":{{{}}},\"suite\":{:?}}}",
        requests / usage.seconds,
        seen.quantile(0.5),
        seen.quantile(0.99),
        seen.quantile(0.999),
        each(microseconds(server.busy)),
        each(microseconds(server.interrupts)),
        server.percent(server.busy),
        server.percent(server.steal),
        load.percent(load.busy),
        load.percent(load.steal),
        seen.complete,
        seen.sent,
        seen.answered,
        seen.open(),
        reasons(&seen.connection_errors),
        seen.failed.values().sum::<u64>(),
        seen.retried,
        seen.reopened,
        reasons(&seen.failed),
        seen.negotiated,
    ))
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWriteExt, BufWriter, ReadBuf, duplex};

    use super::*;
    use crate::client::Slot;
    use crate::machine::{Core, Usage};

    fn line(seen: &Seen, rate: f64) -> String {
        let usage = Usage {
            seconds: 2.01,
            server: [0.0; 3],
            cores: vec![
                Core {
                    busy: 1.0,
                    ..Core::default()
                };
                2
            ],
        };
        report(seen, &usage, 0.0, planned(rate, 2.0).unwrap()).unwrap()
    }

    fn client() -> Client {
        Client {
            address: String::new(),
            h2: false,
            slots: 1,
            path: "/0k".into(),
            size: 0,
            upload: 0,
            announced: true,
            interval: Some(Duration::from_millis(50)),
            tls: connector(false).unwrap(),
            seen: RefCell::new(Seen {
                recording: true,
                ..Seen::default()
            }),
        }
    }

    struct Reset;

    impl AsyncRead for Reset {
        fn poll_read(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            _: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_io_error_counts_once_even_on_retry() {
        for h2 in [false, true] {
            for operation in ["read", "write", "flush"] {
                let client = client();
                let mut slots = [Slot::new(Instant::now())].into();
                let (near, far) = duplex(4096);
                if operation != "read" {
                    drop(far);
                }
                // A buffered write only meets the closed peer at flush.
                let capacity = if operation == "flush" { 4096 } else { 0 };
                let stream = io::join(Reset, BufWriter::with_capacity(capacity, near));
                if h2 {
                    crate::h2::connection(&client, stream, &mut slots)
                        .await
                        .unwrap();
                } else {
                    crate::h1::connection(&client, stream, &mut slots)
                        .await
                        .unwrap();
                }
                let seen = client.seen.borrow();
                assert_eq!(
                    seen.connection_errors.values().sum::<u64>(),
                    1,
                    "{operation} h2={h2}"
                );
                let reason = seen.connection_errors.keys().next().unwrap();
                assert!(reason.starts_with(operation), "{reason}");
                assert_eq!(seen.sent, u64::from(operation == "read"));
                assert_eq!(seen.retried, u64::from(!h2));
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_non_finite_target_is_refused_before_warm_up() {
        for (rate, seconds) in [("1e308", "2"), ("inf", "2"), ("NaN", "2"), ("1", "inf")] {
            let options = Options::new(&[
                format!("rate={rate}"),
                format!("for={seconds}"),
                "c=0".into(),
            ])
            .unwrap();
            let result = tokio::time::timeout(Duration::from_millis(1), run(&options)).await;
            let error = result.expect("started warm-up").unwrap_err();
            assert!(error.to_string().contains("must be finite"), "{error}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_counts_the_request_waiting_for_an_answer() {
        let client = client();
        let mut slots = [Slot::new(Instant::now())].into();
        let (near, mut far) = duplex(4096);
        let mut request = crate::h1::request(&client.path, 0, true);
        tokio::select! {
            end = crate::h1::connection(&client, near, &mut slots) => panic!("{end:?}"),
            () = async {
                far.read_exact(&mut request).await.unwrap();
                far.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await.unwrap();
                far.read_exact(&mut request).await.unwrap();
            } => {}
        }
        let result = line(&client.seen.borrow(), 20.0);
        for field in [
            r#""done":1,"#,
            r#""sent":2,"#,
            r#""answered":1,"#,
            r#""failed":0,"#,
            r#""open":1,"#,
            r#""planned":40,"#,
        ] {
            assert!(result.contains(field), "{field} missing from {result}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_belongs_to_the_first_send_even_after_warm_up() {
        for warm in [false, true] {
            let client = client();
            client.seen.borrow_mut().recording = !warm;
            let mut slots = [Slot::new(Instant::now())].into();
            let (near, mut far) = duplex(4096);
            far.shutdown().await.unwrap();
            crate::h1::connection(&client, near, &mut slots)
                .await
                .unwrap();
            assert_eq!(client.seen.borrow().retried, 1);
            assert_eq!(client.seen.borrow().open(), u64::from(!warm));

            client.seen.borrow_mut().recording = true;
            let (near, mut far) = duplex(4096);
            far.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n")
                .await
                .unwrap();
            crate::h1::connection(&client, near, &mut slots)
                .await
                .unwrap();
            let seen = client.seen.borrow();
            assert!(seen.connection_errors.is_empty());
            assert_eq!(seen.complete, 1);
            assert_eq!(seen.sent, u64::from(!warm));
            assert_eq!(seen.answered, seen.sent);
            assert_eq!(seen.open(), 0);
        }
    }

    #[test]
    fn no_fixed_rate_has_no_request_target() {
        let result = line(&Seen::default(), 0.0);
        assert!(result.contains(r#""planned":null,"#), "{result}");
    }
}
