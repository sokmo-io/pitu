//! The first send and the single fresh connection allowed after a write.
use std::future::poll_fn;
use std::task::{Poll, ready};

use http::{Request, Response};
use pitu_http::{Connection, Error, Stage};
use tokio::time::{Instant, timeout_at};

use super::{
    Exchange, Failure, Gateway, Outgoing, Socket, Transfer, advance, http_failure, others_first,
    overdue,
};
use crate::proxy::Destination;
use crate::server::transfer::Cut;
use crate::watch::{Alarm, Watch};

impl Gateway {
    // On a warm connection, put the request straight into its exchange.
    // Otherwise the visitor future also holds space for the original request.
    pub(super) fn start_exchange(
        &self,
        request: Request<Outgoing>,
        settings: pitu_http::Settings,
        kept: Option<Connection<Socket>>,
        destination: &Destination<'_>,
    ) -> impl Future<Output = Result<(Result<Box<Exchange>, Error>, bool), Failure>> {
        let send =
            move |connection: Connection<Socket>| connection.send(request, settings).map(Box::new);
        let started = match kept {
            Some(connection) => Ok(send(connection)),
            None => Err(Box::pin(
                async move { self.dial(destination).await.map(send) },
            )),
        };
        async move {
            match started {
                Ok(exchange) => Ok((exchange, true)),
                Err(open) => Ok((open.await?, false)),
            }
        }
    }

    pub(super) async fn repeat(
        &self,
        send: impl FnOnce(Connection<Socket>) -> Exchange,
        since: Instant,
        destination: &Destination<'_>,
        watch: &Watch,
    ) -> Result<(Box<Exchange>, Response<()>), Failure> {
        // Give the visitor engine a poll to notice a simultaneous departure.
        others_first().await;
        let (limit, late) = overdue(Stage::Sent, destination.limits());
        let deadline = since + limit;
        let check = || {
            if watch.expired() || watch.connection_expired() {
                Err(Failure::Client(Cut::Unreadable))
            } else if Instant::now() >= deadline {
                Err(late)
            } else {
                Ok(())
            }
        };
        check()?;
        let connection = timeout_at(deadline, self.dial(destination))
            .await
            .map_err(|_| late)??;
        check()?;
        let mut exchange = Box::new(send(connection));
        let mut last_write = Instant::now();
        let mut alarm = Alarm::default();
        let head = poll_fn(|cx| {
            check()?;
            let before = exchange.sent_bytes();
            let head = exchange.poll_head(cx);
            if exchange.sent_bytes() != before {
                if before == 0 {
                    self.load.repeats.add(1);
                }
                last_write = Instant::now();
            }
            if let Poll::Ready(head) = head {
                return Poll::Ready(head.map_err(|e| Failure::Application(http_failure(&e))));
            }
            let (limit, failure) = overdue(exchange.stage(), destination.limits());
            let end = last_write + limit;
            ready!(alarm.poll(cx, end.min(deadline)));
            Poll::Ready(Err(if end < deadline { failure } else { late }))
        })
        .await?;
        Ok((exchange, head))
    }
}

pub(super) fn wait_for_head(
    exchange: &mut Exchange,
    transfer: Option<&Transfer>,
    since: &mut Instant,
    destination: &Destination<'_>,
    watch: &Watch,
) -> impl Future<Output = Result<Result<Response<()>, Error>, Failure>> {
    let mut alarm = Alarm::default();
    poll_fn(move |cx| {
        let head = if let Some(transfer) = transfer {
            advance(exchange, transfer, cx, Exchange::poll_head)
        } else {
            let sent = exchange.sent_bytes();
            let head = exchange.poll_head(cx);
            if exchange.sent_bytes() != sent {
                *since = Instant::now();
            }
            head
        };
        if let Poll::Ready(head) = head {
            return Poll::Ready(Ok(head));
        }
        let (limit, failure) = overdue(exchange.stage(), destination.limits());
        let last = transfer.map_or(*since, |t| t.progress().since);
        ready!(alarm.poll(cx, last + limit));
        Poll::Ready(Err(transfer.map_or(failure, |t| t.blame(failure, watch))))
    })
}
