//! A lookup that is still in line can be cancelled. One already running cannot.

use std::cell::Cell;
use std::fs;
use std::pin::{Pin, pin};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Waker};
use std::time::Duration;

use http_body_util::BodyExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

use super::{Gateway, Owner};
use crate::config::Config;
use crate::disk::{Disk, tests::hold_thread};
use crate::failures::Writer;
use crate::live::Live;
use crate::maintenance::{TestFolder, test_folder};
use crate::server::{Log, Origin, gateway::metrics::gateway};

const LOOKUP_LIMIT: Duration = Duration::from_secs(5);
const WATCHDOG: Duration = Duration::from_secs(20);

// Only the next lookup submitted by this test carries the gate to its disk thread.
thread_local! {
    pub(super) static NEXT: Cell<Option<Box<dyn Fn() + Send + Sync>>> = Cell::default();
}

fn sites() -> (TestFolder, Arc<Gateway>, Origin) {
    let root = test_folder();
    let shop = root.path().join("pages/shop");
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(shop.join("app.css"), "shop").unwrap();
    fs::write(other.join("app.css"), "other").unwrap();
    let text = format!(
        "[[sites]]\nhost='example.com'\nport=8001\npublic='{}'\n\
         [[sites]]\nhost='other.example.com'\nport=8002\npublic='{}'",
        shop.display(),
        other.display()
    );
    let live = Live::new(Config::parse(&text).unwrap()).unwrap();
    let (gateway, origin) = gateway(&Arc::new(live), 0);
    (root, gateway, origin)
}

fn start(request: Pin<&mut impl Future>) {
    assert!(
        request
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
}

fn hang(request: Pin<&mut impl Future>) -> mpsc::Sender<()> {
    let (started, running) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    NEXT.set(Some(Box::new(move || {
        started.send(()).unwrap();
        let _ = gate.lock().unwrap().recv_timeout(WATCHDOG);
    })));
    start(request);
    running.recv_timeout(WATCHDOG).unwrap();
    release
}

async fn application(gateway: &Arc<Gateway>, origin: &Origin, path: &str) {
    let owner = Owner::new(&gateway.view.current().config().sites[0]);
    let (near, mut app) = duplex(4096);
    gateway.keep_test(owner, near);
    let (mut visitor, socket) = duplex(4096);
    let request = format!("GET {path} HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n");
    visitor.write_all(request.as_bytes()).await.unwrap();
    let (_stop, stopping) = watch::channel(false);
    let server = Arc::clone(gateway).http1(socket, origin, stopping);
    let respond = async {
        let expected = format!("GET {path} HTTP/1.1\r\n");
        let mut line = vec![0; expected.len()];
        app.read_exact(&mut line).await.unwrap();
        assert_eq!(line, expected.as_bytes());
        app.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\napp")
            .await
            .unwrap();
    };
    tokio::join!(server, respond);
    let mut reply = String::new();
    visitor.read_to_string(&mut reply).await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    assert!(reply.ends_with("\r\n\r\napp"), "{reply}");
}

async fn file(gateway: &Arc<Gateway>, site: usize) -> Option<http::Response<super::Answer>> {
    let revision = gateway.view.current();
    let site = &revision.config().sites[site];
    let request = http::Request::get("/app.css")
        .body(())
        .unwrap()
        .into_parts()
        .0;
    gateway.file(&revision, site, &request, false, false).await
}

#[tokio::test]
async fn one_stuck_lookup_leaves_another_site_and_the_application_running() {
    let (_root, mut gateway, origin) = sites();
    Arc::get_mut(&mut gateway).unwrap().disk = Arc::new(Disk::new(2));
    let mut first = pin!(file(&gateway, 0));
    let release = hang(first.as_mut());

    let other = file(&gateway, 1)
        .await
        .expect("the other site still has a worker");
    assert_eq!(other.status(), 200);
    assert_eq!(
        other.into_body().collect().await.unwrap().to_bytes(),
        "other"
    );
    timeout(LOOKUP_LIMIT, application(&gateway, &origin, "/orders"))
        .await
        .unwrap();
    assert_eq!(gateway.load.files.count(), 1);
    release.send(()).unwrap();
    assert!(first.await.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_stuck_lookup_goes_to_the_application_but_keeps_its_place_until_it_ends() {
    let (_root, mut gateway, origin) = sites();
    let (send, lines) = mpsc::channel();
    let writer = Writer::start(move |line| send.send(line.to_owned()).unwrap()).unwrap();
    Arc::get_mut(&mut gateway).unwrap().log = Log::new(Some(writer.failures()));
    let began = Instant::now();
    let mut request = pin!(application(&gateway, &origin, "/app.css"));
    let release = hang(request.as_mut());
    timeout(LOOKUP_LIMIT + Duration::from_secs(1), request)
        .await
        .unwrap();
    assert_eq!(began.elapsed(), LOOKUP_LIMIT);
    assert_eq!(gateway.load.files.count(), 1);
    drop(writer);
    let line = lines.recv_timeout(WATCHDOG).unwrap();
    assert!(
        line.contains(
            "Site example.com: the disk did not find a file of the public folder in time"
        ),
        "{line}"
    );

    release.send(()).unwrap();
    // The only worker must have finished the abandoned lookup before the next job.
    gateway.disk.begin(|| ()).unwrap().await.unwrap();
    assert_eq!(gateway.load.files.count(), 0);
}

#[tokio::test(start_paused = true)]
async fn with_no_worker_free_only_file_lookups_wait_and_only_for_five_seconds() {
    let (_root, gateway, origin) = sites();
    let _release = hold_thread(&gateway.disk);
    let began = Instant::now();
    let mut queued = pin!(file(&gateway, 0));
    start(queued.as_mut());
    assert_eq!(gateway.load.files.count(), 1);
    timeout(LOOKUP_LIMIT, application(&gateway, &origin, "/orders"))
        .await
        .unwrap();
    let _waiting: Vec<_> = (1..1_024)
        .map(|_| gateway.disk.begin(|| ()).unwrap())
        .collect();
    timeout(LOOKUP_LIMIT, application(&gateway, &origin, "/app.css"))
        .await
        .unwrap();
    assert_eq!(began.elapsed(), Duration::ZERO);
    assert!(
        timeout(LOOKUP_LIMIT + Duration::from_secs(1), queued)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(began.elapsed(), LOOKUP_LIMIT);
    assert_eq!(gateway.load.files.count(), 0);
    assert!(gateway.disk.begin(|| ()).is_ok());
}
