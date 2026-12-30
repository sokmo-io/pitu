use super::*;
use crate::metrics::{End, SiteMetrics};
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};

pub(super) async fn incoming(answer: &'static [u8]) -> Response<Answer> {
    open_answer(answer).await.0
}

async fn open_answer(answer: &[u8]) -> (Response<Answer>, tokio::io::DuplexStream) {
    let (client, mut app) = duplex(1024);
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(client))
        .await
        .unwrap();
    tokio::spawn(connection);
    let request = http::Request::new(Empty::<Bytes>::new());
    let send = async {
        app.read_exact(&mut [0; 4]).await.unwrap();
        app.write_all(answer).await.unwrap();
    };
    let (response, ()) = tokio::join!(sender.send_request(request), send);
    (response.unwrap().map(Answer::Incoming), app)
}

fn measured(response: Response<Answer>, row: &Arc<SiteMetrics>) -> Reply {
    let watch = Arc::new(Watch::new(&crate::config::Server::default()));
    let guard = crate::server::observation::Guard::new(
        Arc::clone(row),
        tokio::time::Instant::now(),
        &watch,
    );
    let guard = Box::new(guard).handoff(&response, false);
    Reply::new(
        response.into_body(),
        watch,
        Reservation::Direct(None),
        Pending::default(),
        None,
        false,
        guard,
    )
}

#[tokio::test(start_paused = true)]
async fn a_broken_read_counts_before_the_delay_and_never_becomes_clean() {
    let row = Arc::default();
    let mut reply = measured(
        incoming(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\npart").await,
        &row,
    );
    assert_eq!(
        reply.frame().await.unwrap().unwrap().data_ref().unwrap(),
        "part"
    );
    std::future::poll_fn(|cx| {
        assert!(Pin::new(&mut reply).poll_frame(cx).is_pending());
        if reply.reading == Reading::Broken {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    assert_eq!(row.answers(End::Application), 1);
    assert!(reply.frame().await.unwrap().is_err());
    Pin::new(&mut reply).read(Why::Read);
    drop(reply);
    assert_eq!(row.response_body_bytes(), 4);
    assert_eq!(row.answers(End::Complete), 0);
    assert_eq!(row.requests(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_possibly_final_part_is_unknown_until_eof() {
    for drain in [false, true] {
        let row = Arc::default();
        let mut reply = measured(incoming(b"HTTP/1.1 200 OK\r\n\r\npart").await, &row);
        assert_eq!(
            reply.frame().await.unwrap().unwrap().data_ref().unwrap(),
            "part"
        );
        if drain {
            assert!(reply.frame().await.is_none());
        }
        drop(reply);
        assert_eq!(
            row.answers(if drain { End::Complete } else { End::Unknown }),
            1
        );
        assert_eq!(row.requests(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stream_alarm_is_distinct_from_a_drop_or_a_short_body() {
    for (read, late, end) in [
        (false, false, End::Left),
        (false, true, End::Limit),
        (true, false, End::Application),
    ] {
        let row = Arc::default();
        let mut response = incoming(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npart").await;
        response
            .headers_mut()
            .insert(header::CONTENT_LENGTH, 9.into());
        let mut reply = measured(response, &row);
        if read {
            reply.frame().await.unwrap().unwrap();
            assert!(reply.is_end_stream());
        }
        if late {
            reply.watch.expire();
            Pin::new(&mut reply).read(Why::Quiet);
        }
        drop(reply);
        assert_eq!(row.answers(end), 1);
        assert_eq!(row.requests(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn empty_handoffs_and_last_parts_stop_the_clock_even_if_kept() {
    for status in [101, 200, 204, 304, 408, 502, 504] {
        let empty = matches!(status, 101 | 204 | 304);
        let body = if empty {
            Full::default()
        } else {
            Full::from("done")
        };
        let response = Response::builder()
            .status(status)
            .header(header::CONTENT_LENGTH, 4)
            .body(Answer::Text(body))
            .unwrap();
        let row = Arc::default();
        let mut reply = measured(response, &row);
        if !empty {
            tokio::time::advance(Duration::from_millis(5)).await;
            reply.frame().await.unwrap().unwrap();
        }
        assert_eq!(row.requests(), 1);
        tokio::time::advance(Duration::from_secs(1)).await;
        reply.watch.expire();
        drop(reply);
        assert_eq!(
            row.responses(Some(StatusCode::from_u16(status).unwrap())),
            1
        );
        assert_eq!(row.answers(End::Complete), 1);
        assert_eq!(row.duration_us(), if empty { 0 } else { 5_000 });
        assert_eq!(row.response_body_bytes(), if empty { 0 } else { 4 });
        assert_eq!(row.requests(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn an_upload_read_after_handoff_does_not_change_the_answer() {
    use crate::server::Arriving;
    use crate::server::observation::Guard;
    let watch = Arc::new(Watch::new(&crate::config::Server::default()));
    let row = Arc::new(SiteMetrics::default());
    let mut guard = Guard::new(Arc::clone(&row), tokio::time::Instant::now(), &watch);
    let response = incoming(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\npart").await;
    let Answer::Incoming(body) = response.into_body() else {
        unreachable!()
    };
    let mut upload = guard.upload(Arriving::Hyper(body));
    let empty = Response::new(Answer::Text(Full::default()));
    assert!(Box::new(guard).handoff(&empty, false).is_none());
    assert_eq!(row.requests(), 1);
    let data = upload.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(data, "part");
    assert_eq!(row.received_bytes(), 0);
    assert_eq!(row.answers(End::Complete), 1);
}

#[tokio::test(start_paused = true)]
async fn only_the_encoded_parts_are_charged_even_when_split() {
    use crate::compression::{Encoding, Offer};
    use crate::server::gateway::tests::gateway_at;
    let (gateway, ..) = gateway_at("", 8001);
    for encoding in Encoding::ALL {
        let (parts, ()) = http::Request::get("/")
            .header(header::ACCEPT_ENCODING, encoding.name())
            .body(())
            .unwrap()
            .into_parts();
        let offer = Offer::application(&parts, true);
        let mut response = Response::builder()
            .header(header::CONTENT_TYPE, "text/plain")
            .header(header::CONTENT_LENGTH, 8192)
            .body(Answer::Text(Full::from(vec![0; 8192])))
            .unwrap();
        gateway.compress(&mut response, offer.as_ref());
        assert_eq!(
            response.headers()[header::CONTENT_ENCODING],
            encoding.name()
        );
        let row = Arc::default();
        let mut reply = measured(response, &row);
        Pin::new(&mut reply).tell_room(5);
        let mut bytes = 0;
        while let Some(frame) = reply.frame().await {
            bytes += frame.unwrap().data_ref().unwrap().len() as u64;
        }
        assert!(bytes > 5 && bytes < 8192);
        assert_eq!(row.response_body_bytes(), bytes);
        assert_eq!(row.requests(), 1);
        assert_eq!(row.answers(End::Complete), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_pending_read_proves_only_the_body_before_the_next_part_is_open() {
    let chunked = "Transfer-Encoding: chunked\r\n\r\n4\r\npart\r\n";
    for (start, next, expected) in [
        (chunked, None, End::Left),
        (chunked, Some("4\r\nlast\r\n0\r\n\r\n"), End::Unknown),
        (chunked, Some("0\r\n\r\n"), End::Complete),
        ("Content-Length: 8\r\n\r\npart", Some("last"), End::Complete),
    ] {
        let row = Arc::default();
        let start = format!("HTTP/1.1 200 OK\r\n{start}");
        let (response, mut app) = open_answer(start.as_bytes()).await;
        let mut reply = measured(response, &row);
        assert_eq!(
            reply.frame().await.unwrap().unwrap().data_ref().unwrap(),
            "part"
        );
        std::future::poll_fn(|cx| {
            assert!(Pin::new(&mut reply).poll_frame(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        if let Some(next) = next {
            app.write_all(next.as_bytes()).await.unwrap();
            let frame = reply.frame().await;
            if next == "0\r\n\r\n" {
                assert!(frame.is_none());
            } else {
                assert_eq!(frame.unwrap().unwrap().data_ref().unwrap(), "last");
            }
            tokio::task::yield_now().await;
        }
        drop(reply);
        assert_eq!(row.answers(expected), 1, "{start:?} {expected:?}");
        assert_eq!(row.requests(), 1);
    }
}
