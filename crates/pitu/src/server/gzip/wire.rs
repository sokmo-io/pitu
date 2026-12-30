//! A compressor that fails after the visitor has received the response head.
use std::convert::Infallible;
use std::future::poll_fn;
use std::sync::Mutex;

use http::Request;
use http_body_util::{BodyExt, Empty};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{DuplexStream, duplex};
use tokio::sync::oneshot;

use super::*;
use crate::compression::Encoding;
use crate::server::reply::{Reading, Reply};
use crate::watch::Watch;

struct Late {
    reply: Reply,
    release: Option<oneshot::Receiver<()>>,
}

impl Body for Late {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Part<Self>> {
        if let Some(wait) = &mut self.release {
            ready!(Pin::new(wait).poll(cx)).unwrap();
            self.release = None;
        }
        Pin::new(&mut self.reply).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.reply.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.reply.size_hint()
    }
}

fn late(encoding: Encoding, release: oneshot::Receiver<()>) -> Response<Late> {
    let pool = Arc::new(Pool::default());
    let source = Answer::Text(Full::from(vec![0; TURN + 1]));
    let (mut compressed, changed) = Compressed::start(
        source,
        pool.take(0, encoding).unwrap(),
        buffer(OUTPUT).unwrap(),
        true,
        None,
    );
    assert!(changed);
    compressed
        .stream
        .as_mut()
        .unwrap()
        .loan
        .encoder()
        .break_stream();
    let settings = crate::config::Server::default();
    let watch = Arc::new(Watch::new(&settings));
    watch.asked(false, &settings);
    watch.answering(Duration::from_secs(20));
    let reply = Reply {
        guard: None,
        body: Answer::Compressed(Box::new(compressed)),
        reading: Reading::Open,
        under_way: false,
        error: None,
        lease: None,
        watch,
        is_refusal: false,
        transfer: None,
        _place: None,
        pending: crate::drops::Pending::default(),
    };
    Response::builder()
        .header("content-encoding", encoding.name())
        .body(Late {
            reply,
            release: Some(release),
        })
        .unwrap()
}

async fn serve(
    encoding: Encoding,
    socket: DuplexStream,
    own: bool,
    h2: bool,
    release: oneshot::Receiver<()>,
) {
    let answer = Mutex::new(Some(late(encoding, release)));
    let give = move || answer.lock().unwrap().take().unwrap();
    if own {
        let app = move |_| std::future::ready(give());
        if h2 {
            let mut connection = pitu_http::http2::Connection::new(
                socket,
                pitu_http::http2::Limits::default(),
                Instant::now(),
                app,
            );
            let _ = poll_fn(|cx| connection.poll(cx, Instant::now())).await;
        } else {
            let mut connection =
                pitu_http::visitor::Connection::new(socket, pitu_http::request::Limits::default());
            let head = connection.head().await.unwrap().unwrap();
            assert!(connection.answer(head, app).await.is_err());
        }
    } else {
        let app = service_fn(move |_| std::future::ready(Ok::<_, Infallible>(give())));
        let io = TokioIo::new(socket);
        if h2 {
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(io, app)
                .await;
        } else {
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(io, app)
                .await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn both_engines_break_the_message_instead_of_ending_it() {
    for encoding in Encoding::ALL {
        for own in [true, false] {
            for h2 in [true, false] {
                let (client, server) = duplex(16384);
                let (release, wait) = oneshot::channel();
                let server = tokio::spawn(serve(encoding, server, own, h2, wait));
                let request = Request::get("https://example.com/").header("host", "example.com");
                let visit = async {
                    if h2 {
                        let (mut sender, connection) = h2::client::handshake(client).await.unwrap();
                        tokio::spawn(connection);
                        let (response, _) = sender
                            .send_request(request.body(()).unwrap(), true)
                            .unwrap();
                        let mut response = response.await.unwrap();
                        assert_eq!(response.headers()["content-encoding"], encoding.name());
                        release.send(()).unwrap();
                        let error = response.body_mut().data().await.unwrap().unwrap_err();
                        assert!(error.is_reset(), "{error}");
                    } else {
                        let (mut sender, connection) =
                            hyper::client::conn::http1::handshake(TokioIo::new(client))
                                .await
                                .unwrap();
                        tokio::spawn(connection);
                        let response = sender
                            .send_request(request.body(Empty::<Bytes>::new()).unwrap())
                            .await
                            .unwrap();
                        assert_eq!(response.headers()["transfer-encoding"], "chunked");
                        release.send(()).unwrap();
                        assert!(response.collect().await.is_err());
                    }
                };
                tokio::time::timeout(Duration::from_secs(5), visit)
                    .await
                    .unwrap();
                server.abort();
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn metrics_do_not_blame_the_source_for_a_failed_encoder() {
    use crate::metrics::{End, SiteMetrics};
    use crate::server::observation::Guard;
    for encoding in Encoding::ALL {
        let (_release, wait) = oneshot::channel();
        let mut reply = late(encoding, wait).into_body().reply;
        let row = Arc::new(SiteMetrics::default());
        let guard = Guard::new(Arc::clone(&row), Instant::now(), &reply.watch);
        let body = std::mem::replace(&mut reply.body, Answer::Text(Full::default()));
        let response = Response::new(body);
        reply.guard = Box::new(guard).handoff(&response, false);
        reply.body = response.into_body();
        assert!(reply.frame().await.unwrap().is_err());
        drop(reply);
        assert_eq!(row.answers(End::Unknown), 1);
        assert_eq!(row.requests(), 1);
    }
}
