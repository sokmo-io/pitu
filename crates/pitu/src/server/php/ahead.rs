//! PHP and slow visitors, without a listening socket.
use http_body_util::BodyExt;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use super::*;
use crate::config::Config;
use crate::live::{Live, View};

fn sites() -> Arc<Gateway> {
    let folder = crate::maintenance::test_folder();
    let root = folder.path().canonicalize().unwrap();
    std::fs::write(root.join("index.php"), "").unwrap();
    let site = |id: &str| {
        // The way to a socket has at most 103 bytes on a Mac, and a test folder takes most.
        let socket = root.join(&id[..1]);
        format!("[[sites]]\nhost='{id}'\npublic={root:?}\nphp={{socket={socket:?}}}\n")
    };
    let config = Config::parse(&(site("shop") + &site("blog"))).unwrap();
    let live = Live::new(config).unwrap().trusting(root);
    let mut gateway = crate::server::gateway::tests::gateway_at("", 8001).0;
    gateway.view = View::new(Arc::new(live));
    Arc::new(gateway)
}

const LIMIT: Duration = Duration::from_secs(10);

async fn request(gateway: &Arc<Gateway>, site: &str) -> (Reading, FromPhp, UnixStream) {
    // Nothing of the body comes with the head.
    request_with(gateway, site, Bytes::new(), b"\x01\x06\0\x01\0\x02\0\0\r\n").await
}

async fn request_with(
    gateway: &Arc<Gateway>,
    site: &str,
    form: Bytes,
    head: &[u8],
) -> (Reading, FromPhp, UnixStream) {
    let (near, mut php) = UnixStream::pair().unwrap();
    let place = gateway.load.upstreams.take(100).unwrap();
    let mut exchange = Exchange::new(
        Socket::new(near, place),
        Params::new(),
        false,
        form.clone(),
        None,
        length(&form),
        Settings::default(),
    )
    .unwrap();
    php.write_all(head).await.unwrap();
    exchange.head().await.unwrap();
    let owner = Owner {
        site: site.into(),
        port: 0,
    };
    let now = gateway.view.current();
    let site = now.config().sites.iter().find(|s| s.has_id(site)).unwrap();
    let site = Program::of(&now, site).unwrap().ahead;
    let ahead = Ahead::new(&gateway.load.for_php, &site);
    let waiting = Arc::new(Waiting::new(ahead.empty()));
    let visitor = FromPhp {
        waiting: Arc::clone(&waiting),
        most: PART,
        size: exchange.size_hint(),
        gateway: Arc::clone(gateway),
        owner: owner.clone(),
    };
    let first = exchange.ready_bytes();
    let reading = Reading {
        ahead,
        exchange: Box::new(exchange),
        turn: None,
        first: (first > 0).then(|| gateway.load.passing.hold(first)),
        working: None,
        waiting,
        transfer: Arc::new(Transfer::new(None)),
        gateway: Arc::clone(gateway),
        owner,
        response: LIMIT,
    };
    (reading, visitor, php)
}

async fn write(php: &mut UnixStream, bytes: usize) {
    for part in vec![b'x'; bytes].chunks(32 * 1024) {
        let [high, low] = u16::try_from(part.len()).unwrap().to_be_bytes();
        php.write_all(&[1, 6, 0, 1, high, low, 0, 0]).await.unwrap();
        php.write_all(part).await.unwrap();
    }
    php.write_all(&[1, 3, 0, 1, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
}

/// Let PHP write until it is done or has to wait for room.
async fn answer(reading: &mut Reading, php: &mut UnixStream, bytes: usize) -> bool {
    let mut writing = pin!(write(php, bytes));
    let mut done = false;
    poll_fn(|cx| {
        if !done {
            done = writing.as_mut().poll(cx).is_ready();
        }
        match reading.poll_answer(cx) {
            Poll::Ready(Some(whole)) => {
                assert!(whole);
                Poll::Ready(true)
            }
            Poll::Ready(None) => Poll::Ready(false),
            Poll::Pending if reading.waiting.state().bytes == AHEAD => Poll::Ready(false),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

#[tokio::test]
async fn a_download_without_a_length_goes_on_past_the_read_ahead_limit() {
    let gateway = sites();
    let (reading, mut visitor, mut php) = request(&gateway, "shop").await;
    let size = 3 * AHEAD + 1;
    visitor.limit_parts(16 * 1024);
    let download = async {
        let mut received = 0;
        while let Some(frame) = visitor.frame().await {
            let part = frame.unwrap().into_data().unwrap();
            assert!((1..=16 * 1024).contains(&part.len()));
            assert!(part.iter().all(|&byte| byte == b'x'));
            received += part.len();
        }
        assert_eq!(received, size);
    };
    timeout(LIMIT, async {
        tokio::join!(write(&mut php, size), reading.run(LIMIT, LIMIT), download);
    })
    .await
    .unwrap();
    assert_eq!(gateway.load.for_php.count(), 0);
    assert_eq!(gateway.load.passing.count(), 0);
}

#[tokio::test]
async fn each_event_buys_the_stream_another_idle_interval() {
    use crate::server::{Reply, transfer::Reservation};

    let gateway = sites();
    let (reading, visitor, mut php) = request(&gateway, "shop").await;
    let watch = Arc::new(Watch::of_request(
        &crate::config::Server::default(),
        Arc::default(),
    ));
    let mut reply = Reply::new(
        Answer::Php(Box::new(visitor)),
        Arc::clone(&watch),
        Reservation::Direct(None),
        crate::drops::Pending::default(),
        None,
        false,
        None,
    );
    tokio::time::pause();
    let idle = Duration::from_secs(60);
    watch.answering(idle);
    let reader = tokio::spawn(reading.run(LIMIT, idle));
    // An hour of events, each farther apart than PHP had to answer.
    for _ in 0..80 {
        tokio::time::advance(Duration::from_secs(45)).await;
        assert!(watch.deadline().unwrap() > Instant::now());
        php.write_all(b"\x01\x06\0\x01\0\x09\0\0data: x\n\n")
            .await
            .unwrap();
        let mut event = Vec::new();
        while event.len() < 9 {
            let frame = timeout(LIMIT, reply.frame())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            event.extend(frame.into_data().unwrap());
        }
        assert_eq!(event, b"data: x\n\n");
        // Asking for more tells the watch that the visitor took this event.
        poll_fn(|cx| {
            assert!(Pin::new(&mut reply).poll_frame(cx).is_pending());
            Poll::Ready(())
        })
        .await;
    }
    tokio::time::advance(idle).await;
    assert_eq!(watch.deadline(), Some(Instant::now()));
    drop(reply);
    timeout(LIMIT, reader).await.unwrap().unwrap();
    assert_eq!(gateway.load.upstreams.count(), 0);
}

#[tokio::test]
async fn slow_visitors_of_one_site_leave_room_for_php_of_another() {
    let gateway = sites();
    let mut slow = Vec::new();
    timeout(LIMIT, async {
        for _ in 0..FOR_ANSWERS / AHEAD {
            let (mut reading, visitor, mut php) = request(&gateway, "shop").await;
            answer(&mut reading, &mut php, AHEAD).await;
            let full = visitor.waiting.state().bytes == AHEAD;
            slow.push(visitor);
            if !full {
                break;
            }
        }
        let (mut reading, mut visitor, mut php) = request(&gateway, "blog").await;
        let free = answer(&mut reading, &mut php, 1000).await;
        if !free {
            assert!(
                pin!(visitor.frame())
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop()))
                    .is_pending()
            );
            assert!(reading.read().await);
        }
        drop(reading);
        assert!(
            free,
            "PHP of the blog waited for its visitor with {} bytes held",
            gateway.load.for_php.count()
        );
        assert_eq!(gateway.load.upstreams.count(), 0);
        assert_eq!(visitor.collect().await.unwrap().to_bytes().len(), 1000);
        assert_eq!(gateway.load.for_php.count(), 18 << 20);
        drop(slow);
        assert_eq!(gateway.load.for_php.count(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn room_returned_by_another_site_wakes_a_reader() {
    let gateway = sites();
    let _forms = gateway.load.for_php.hold(FOR_ANSWERS - 5 * PART);
    let (mut blog, other, mut php) = request(&gateway, "blog").await;
    assert!(answer(&mut blog, &mut php, PART).await);
    let (mut shop, slow, mut php) = request(&gateway, "shop").await;
    answer(&mut shop, &mut php, 3 * PART).await;
    assert_eq!(slow.waiting.state().bytes, 3 * PART);
    let (waiting, visitor, mut php) = request(&gateway, "shop").await;
    write(&mut php, 1000).await;
    tokio::time::pause();
    let (tx, rx) = tokio::sync::oneshot::channel();
    let reader = tokio::spawn(async move {
        let mut run = pin!(waiting.run(LIMIT, LIMIT));
        poll_fn(|cx| {
            assert!(run.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        tx.send(()).unwrap();
        run.await;
    });
    rx.await.unwrap();
    assert_eq!(gateway.load.for_php.count(), FOR_ANSWERS - PART);
    // It looks more than once.
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(other);
    timeout(LIMIT, reader).await.unwrap().unwrap();
    assert_eq!(visitor.collect().await.unwrap().to_bytes().len(), 1000);
    drop(slow);
    assert_eq!(gateway.load.for_php.count(), FOR_ANSWERS - 5 * PART);
}

/// What the site and the server hold for answers read ahead.
fn held(gateway: &Gateway, reading: &Reading) -> (usize, usize) {
    (reading.ahead.site(), gateway.load.for_php.count())
}

#[tokio::test]
async fn every_end_of_an_answer_gives_its_room_back() {
    let gateway = sites();
    // The visitor leaves in the middle of a part, while PHP still writes.
    let (mut reading, mut visitor, mut php) = request(&gateway, "shop").await;
    answer(&mut reading, &mut php, AHEAD).await;
    assert_eq!(held(&gateway, &reading), (AHEAD, AHEAD));
    // It has all that one request may have, so only its own visitor can help.
    let mut cx = Context::from_waker(Waker::noop());
    assert!(reading.poll_answer(&mut cx).is_pending());
    visitor.limit_parts(1000);
    let part = visitor.frame().await.unwrap().unwrap();
    assert_eq!(held(&gateway, &reading), (AHEAD - 1000, AHEAD - 1000));
    drop(visitor);
    assert_eq!(held(&gateway, &reading), (0, 0));
    assert_eq!(poll_fn(|cx| reading.poll_answer(cx)).await, Some(false));
    drop((reading, part));

    // PHP dies in the middle, and what it wrote still waits for the visitor.
    let (mut reading, visitor, mut php) = request(&gateway, "shop").await;
    php.write_all(b"\x01\x06\0\x01\0\x05\0\0short")
        .await
        .unwrap();
    poll_fn(|cx| {
        assert!(reading.poll_answer(cx).is_pending());
        if reading.waiting.state().bytes == 5 {
            return Poll::Ready(());
        }
        Poll::Pending
    })
    .await;
    assert_eq!(held(&gateway, &reading), (5, 5));
    drop(php);
    assert!(!timeout(LIMIT, reading.read()).await.unwrap());
    assert_eq!(held(&gateway, &reading), (5, 5));
    assert!(visitor.collect().await.is_err());
    assert_eq!(held(&gateway, &reading), (0, 0));
}

#[tokio::test]
async fn what_an_engine_holds_leaves_less_room_to_read_ahead() {
    let gateway = sites();
    let engine = gateway.load.passing.hold(FOR_ANSWERS);
    let (mut reading, visitor, mut php) = request(&gateway, "shop").await;
    write(&mut php, 1000).await;
    assert_eq!(poll_fn(|cx| reading.poll_answer(cx)).await, None);
    assert_eq!(held(&gateway, &reading), (0, 0));
    drop(engine);
    assert!(timeout(LIMIT, reading.read()).await.unwrap());
    drop(visitor);
}

#[tokio::test]
async fn without_room_the_form_still_goes_to_php_and_the_start_of_the_answer_to_its_visitor() {
    let gateway = sites();
    let _forms = gateway.load.for_php.hold(FOR_ANSWERS);
    let form = Bytes::from(vec![b'x'; 4 << 20]);
    let head = b"\x01\x06\0\x01\0\x07\0\0\r\nstart";
    let (mut reading, visitor, mut php) = request_with(&gateway, "shop", form, head).await;
    assert_ne!(reading.exchange.stage(), Stage::Sent);
    assert_eq!(gateway.load.passing.count(), 5);
    // The visitor asks for nothing, and PHP takes the form before it goes on.
    let taking = async {
        let mut taken = vec![0; 64 * 1024];
        while tokio::io::AsyncReadExt::read(&mut php, &mut taken)
            .await
            .unwrap()
            > 0
        {}
    };
    let sending = async {
        let mut read = pin!(reading.read());
        tokio::select! {
            _ = &mut read => unreachable!("PHP has not answered"),
            () = taking => {}
        }
    };
    timeout(LIMIT, sending).await.unwrap();
    assert_eq!(visitor.waiting.state().bytes, 5);
    assert_eq!(held(&gateway, &reading), (0, FOR_ANSWERS));
    assert_eq!(gateway.load.passing.count(), 5);
    drop((reading, visitor));
    assert_eq!(gateway.load.passing.count(), 0);
}

#[tokio::test]
async fn a_visitor_can_still_ask_for_a_part_without_room() {
    let gateway = sites();
    let (mut reader, mut visitor, mut php) = request(&gateway, "shop").await;
    let forms = gateway.load.for_php.hold(FOR_ANSWERS);
    write(&mut php, 1000).await;
    assert_eq!(poll_fn(|cx| reader.poll_answer(cx)).await, None);
    let (whole, frame) = timeout(LIMIT, async {
        tokio::join!(reader.read(), visitor.frame())
    })
    .await
    .unwrap();
    assert!(whole);
    let bytes = frame.unwrap().unwrap().into_data().unwrap();
    assert_eq!(bytes.len(), 1000);
    assert_eq!(gateway.load.passing.count(), 1000);
    assert_eq!(gateway.load.for_php.count(), FOR_ANSWERS);
    drop((forms, bytes));
    assert_eq!(gateway.load.passing.count(), 0);
}

#[tokio::test]
async fn a_site_keeps_its_share_across_reloads_even_when_it_changes_socket() {
    let folder = crate::maintenance::test_folder();
    let root = folder.path().canonicalize().unwrap();
    std::fs::write(root.join("index.php"), "").unwrap();
    let site = |id: &str, socket: &str| {
        let socket = root.join(socket);
        format!(
            "[[sites]]\nid='{id}'\nhost='{id}.example.com'\npublic={root:?}\nphp={{socket={socket:?},processes=2}}\n"
        )
    };
    let blog = site("blog", "s");
    let config = Config::parse(&(site("shop", "s") + &blog)).unwrap();
    let live = Live::new(config).unwrap().trusting(root.clone());
    let mut gateway = crate::server::gateway::tests::gateway_at("", 8001).0;
    gateway.view = View::new(Arc::new(live));
    let gateway = Arc::new(gateway);
    let forms = gateway.load.for_php.hold(FOR_ANSWERS - 4 * PART);
    let (mut shop, mut slow, mut php) = request(&gateway, "shop").await;
    answer(&mut shop, &mut php, 3 * PART).await;
    assert_eq!(slow.waiting.state().bytes, 3 * PART);
    drop(shop);
    let (mut other, visitor, mut php) = request(&gateway, "blog").await;
    assert!(answer(&mut other, &mut php, 1000).await);
    drop((other, visitor));

    let path = root.join("next.toml");
    for next in [blog.clone(), site("shop", "n") + &blog] {
        std::fs::write(&path, next).unwrap();
        gateway.view.live().reload(&path).unwrap();
    }
    let (mut new, visitor, mut php) = request(&gateway, "shop").await;
    write(&mut php, 1000).await;
    assert_eq!(poll_fn(|cx| new.poll_answer(cx)).await, None);
    slow.limit_parts(1);
    let byte = slow.frame().await.unwrap().unwrap();
    assert_eq!(gateway.load.passing.count(), 1);
    drop(byte);
    assert!(timeout(LIMIT, new.read()).await.unwrap());
    assert_eq!(visitor.collect().await.unwrap().to_bytes().len(), 1000);
    drop((new, slow, forms));
    assert_eq!(gateway.load.for_php.count(), 0);
}
