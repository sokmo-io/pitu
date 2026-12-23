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

/// Print one line of JSON with the results.
pub async fn run(options: &Options) -> Result<(), Error> {
    let h2 = options.text("proto", "h1") == "h2";
    let (path, size, upload, announced) = request(options.text("size", "1"))?;
    let connections = options.number("c", 16.0)? as u32;
    let slots = options.number("m", 1.0)? as u32;
    let slots = if h2 { slots } else { 1 };
    let rate = options.number("rate", 0.0)?;
    let warm = Duration::from_secs_f64(options.number("warm", 2.0)?);
    let time = Duration::from_secs_f64(options.number("for", 8.0)?);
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
    print(&client.seen.borrow(), &usage, memory(group))
}

fn print(seen: &Seen, usage: &crate::machine::Usage, memory: f64) -> Result<(), Error> {
    let requests = seen.complete as f64;
    let each = |time: f64| time / requests.max(1.0);
    let [all, user, system] = usage.server.map(each);
    let [server, load, ..] = usage.cores[..] else {
        return Err("the comparison needs two processors".into());
    };
    let failed = seen.failed.iter();
    let failed: Vec<_> = failed.map(|(why, n)| format!("{why:?}:{n}")).collect();
    println!(
        "{{\"rps\":{:.0},\"p50\":{},\"p99\":{},\"p999\":{},\
         \"web_us\":{all:.2},\"user_us\":{user:.2},\"system_us\":{system:.2},\
         \"core_us\":{:.2},\"soft_us\":{:.2},\"core_busy\":{:.1},\"core_steal\":{:.1},\
         \"load_busy\":{:.1},\"load_steal\":{:.1},\"mem\":{memory:.1},\"done\":{},\
         \"failed\":{},\"retried\":{},\"reopened\":{},\"reasons\":{{{}}},\"suite\":{:?}}}",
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
        seen.failed.values().sum::<u64>(),
        seen.retried,
        seen.reopened,
        failed.join(","),
        seen.negotiated,
    );
    Ok(())
}
