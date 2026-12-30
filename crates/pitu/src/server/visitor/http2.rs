//! Visitors over HTTP/2 through [`pitu_http`], which `visitor_engine` turns on.
//!
//! One task serves a connection with all of its requests, and one timer all limits on
//! time.

use std::future::poll_fn;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Poll, ready};
use std::time::Duration;

use http::Request;
use pitu_http::http2::{Connection, Deadline, Limits, Unserved};
use pitu_http::visitor::Upload;
use tokio::sync::watch;
use tokio::time::Instant;

use super::super::{Facts, Farewell, Gateway, Origin, Reply, amount, seconds};
use super::{Arriving, words};
use crate::dates;
use crate::watch::{Alarm, ClientSocket, Uploads, Watch};

impl Gateway {
    /// Serve HTTP/2 until the connection ends.
    pub(in crate::server) async fn visitor_http2<S: ClientSocket>(
        self: Arc<Self>,
        stream: S,
        origin: &Origin,
        mut stopping: watch::Receiver<bool>,
    ) {
        let limits = {
            let revision = self.view.current();
            let server = revision.server();
            Limits {
                head_bytes: amount(server.header_kib) << 10,
                head_time: seconds(server.header_seconds),
                idle_time: seconds(server.idle_seconds),
                // The upload of each request has a pace already, and its end is a 408.
                upload_grace: None,
                patience: self.patience,
            }
        };
        let uploads = Arc::new(Uploads::default());
        let mut is_held = false;
        let application = |request: Request<Upload>| {
            let facts = Facts {
                origin,
                many: true,
                tells_room: true,
                agreed: None,
                // The engine sees the upload itself.
                uploading: None,
            };
            let uploads = Arc::clone(&uploads);
            let watch = Arc::new(Watch::of_request(self.view.current().server(), uploads));
            let request = request.map(Arriving::Own);
            self.answer(request, facts, watch)
        };
        let connection = Connection::new(stream, limits, Instant::now(), application);
        let connection = connection.dated(dates::now).limited(quiet_time);
        let connection = connection.shared(origin.drops.is_some());
        // A request has its place until its answer left, not only until Pitu read it.
        let connection = connection.refusing(Reply::is_refusal).keeping(Reply::read);
        let mut connection = connection.telling(Reply::tell_room).leaving(S::left);
        let mut stop = pin!(async {
            let _ = stopping.wait_for(|&stop| stop).await;
        });
        let mut farewell = Farewell::default();
        let mut alarm = Alarm::default();
        poll_fn(|cx| {
            if farewell.is_due(&self, origin, || stop.as_mut().poll(cx).is_ready()) {
                connection.goodbye().say();
            }
            loop {
                // The visitor heard why it ended, or is gone.
                let polled = connection.poll_with_events(
                    cx,
                    Instant::now(),
                    |deadline| match deadline {
                        Deadline::Stream(reply) => reply.watch.expire(),
                        Deadline::Connection => uploads.expire_connection(),
                    },
                    |reason| {
                        if let Some(counts) = &self.view.live().counts {
                            counts.refused(reason);
                        }
                        match reason {
                            Unserved::Rule(refusal) => words(refusal),
                            Unserved::Streams | Unserved::Headers => None,
                        }
                    },
                );
                if polled.is_ready() {
                    return Poll::Ready(());
                }
                if connection.is_full() != is_held {
                    is_held = !is_held;
                    uploads.set_held(is_held);
                }
                connection.limit_head(|| self.view.live().head_time());
                connection.limit_quiet(|| self.view.live().idle_time());
                let Some(deadline) = connection.deadline() else {
                    return Poll::Pending;
                };
                ready!(alarm.poll(cx, deadline));
            }
        })
        .await;
    }
}

/// The limit of a site on the time without a byte.
fn quiet_time(reply: &Reply) -> Duration {
    reply.watch.result().1
}
