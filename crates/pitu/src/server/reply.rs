//! The answer on its way to the visitor: where its body comes from, what it holds until it is gone, and the short
//! ones that Pitu writes itself.

use std::mem;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use http::header::{self, HeaderMap, HeaderValue};
use http::{Response, StatusCode};
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use pitu_http::http2::Why;

use super::exchange::{EarlyAnswer, Own};
use super::files::Sending;
use super::php::{FromPhp, Whole};
use super::transfer::Reservation;
use super::{BoxError, Gateway, Lease, Origin, Transfer};
use crate::drops::Pending;
use crate::failures::Reason;
use crate::parts::Waiting;
use crate::watch::Watch;

/// Where a response body comes from.
pub(super) enum Answer {
    /// From Pitu itself.
    Text(Full<Bytes>),
    /// From an application, through hyper.
    Incoming(Incoming),
    /// From an application, through [`pitu_http`].
    Own(Own),
    /// The same, while the request is still on its way.
    Early(EarlyAnswer),
    /// A file that is too large for one part. On the heap, or every answer would have room
    /// for it.
    File(Box<Sending>),
    /// From PHP.
    Php(Box<FromPhp>),
    /// The same, when all of it came with the head.
    Whole(Whole),
    Compressed(Box<super::gzip::Compressed<Answer>>),
}

impl Body for Answer {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        match self.get_mut() {
            Self::Compressed(body) => Pin::new(body).poll_frame(cx),
            Self::Text(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Incoming(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Own(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Early(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::File(body) => Pin::new(body).poll_frame(cx),
            Self::Php(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
            Self::Whole(body) => Pin::new(body).poll_frame(cx).map_err(Into::into),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Compressed(body) => body.is_end_stream(),
            Self::Text(body) => body.is_end_stream(),
            Self::Incoming(body) => body.is_end_stream(),
            Self::Own(body) => body.is_end_stream(),
            Self::Early(body) => body.is_end_stream(),
            Self::File(body) => body.is_end_stream(),
            Self::Php(body) => body.is_end_stream(),
            Self::Whole(body) => body.is_end_stream(),
        }
    }

    fn size_hint(&self) -> SizeHint {
        match self {
            Self::Compressed(body) => body.size_hint(),
            Self::Text(body) => body.size_hint(),
            Self::Incoming(body) => body.size_hint(),
            Self::Own(body) => body.size_hint(),
            Self::Early(body) => body.size_hint(),
            Self::File(body) => body.size_hint(),
            Self::Php(body) => body.size_hint(),
            Self::Whole(body) => body.size_hint(),
        }
    }
}

/// How far an engine is with a response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// There can be more.
    Open,
    /// The application sent all of it.
    Complete,
    /// Some readers are at the end after an error too.
    Broken,
    /// Nobody asks for more, and the application and the watch know it.
    Over,
}

/// Whether Pitu asked an HTTP/2 connection to end.
#[derive(Debug, Default)]
pub(super) struct Farewell {
    is_said: bool,
    /// The version of the configuration at the last look.
    seen: u32,
}

impl Farewell {
    /// Whether to ask it now, once. That is when Pitu `stops`, or when a reload changed
    /// whether a proxy opened the connection. Its counts and its engine were made for the one
    /// or the other, and those of the next connection are right.
    ///
    /// Without a reload since the last look, this reads one number. No reload wakes a
    /// connection for it.
    pub(super) fn is_due(
        &mut self,
        gateway: &Gateway,
        origin: &Origin,
        stops: impl FnOnce() -> bool,
    ) -> bool {
        if self.is_said {
            return false;
        }
        let version = gateway.view.version();
        let is_new = mem::replace(&mut self.seen, version) != version;
        let is_outdated =
            || gateway.view.current().is_proxy(origin.address) != origin.drops.is_some();
        self.is_said = stops() || (is_new && is_outdated());
        self.is_said
    }
}

/// A response body on its way to the client. It holds everything that the
/// request uses, and dropping it gives all of that back.
pub(super) struct Reply {
    pub(super) guard: Option<Box<super::observation::Guard>>,
    pub(super) body: Answer,
    pub(super) reading: Reading,
    /// A part is with the engine. It asks for the next one when that is gone.
    pub(super) under_way: bool,
    /// Why the body ends too early. The engine hears it one turn later, because it
    /// throws away what it did not write until then.
    pub(super) error: Option<BoxError>,
    /// Of the client that hyper is. On the heap, or every answer would have room for it.
    pub(super) lease: Option<Box<Lease>>,
    pub(super) watch: Arc<Watch>,
    /// Pitu answers the request itself, and no application.
    pub(super) is_refusal: bool,
    /// Has the place of the request, unless there was none.
    pub(super) transfer: Option<Arc<Transfer>>,
    /// Only the reply needs the place when nothing else can outlive it.
    pub(super) _place: Option<super::Place>,
    /// Counts the request if it ends before the answer does.
    pub(super) pending: Pending,
}

impl Body for Reply {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if this.under_way {
            this.under_way = false;
            this.watch.body_sent();
        }
        if let Some(error) = this.error.take() {
            return Poll::Ready(Some(Err(error)));
        }
        let Poll::Ready(frame) = poll_data(&mut this.body, cx) else {
            if let Some(guard) = &mut this.guard {
                guard.pending();
            }
            return Poll::Pending;
        };
        if let Some(Err(error)) = frame {
            this.reading = Reading::Broken;
            let cut = this.transfer.as_ref().and_then(|t| t.cut());
            let (evidence, reason) = super::observation::failure(this.source(), &error, cut);
            if let Some(mut guard) = this.guard.take() {
                guard.broken(evidence);
            }
            if cut.is_none() {
                this.note_cut_off(reason);
            }
            this.error = Some(error);
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        if let Some(guard) = &mut this.guard {
            let size = frame
                .as_ref()
                .and_then(|f| f.as_ref().ok())
                .and_then(Frame::data_ref)
                .map(Bytes::len);
            if guard.part(&this.body, size) {
                this.guard = None;
            }
        }
        this.under_way = frame.is_some();
        this.reading = if this.under_way {
            Reading::Open
        } else {
            Reading::Complete
        };
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        self.end();
    }
}

impl Reply {
    pub(super) fn new(
        body: Answer,
        watch: Arc<Watch>,
        reservation: Reservation,
        pending: Pending,
        lease: Option<Box<Lease>>,
        is_refusal: bool,
        guard: Option<Box<super::observation::Guard>>,
    ) -> Self {
        let (transfer, place) = match (reservation, watch.waiting()) {
            (Reservation::Shared(transfer), _) => (Some(transfer), None),
            (Reservation::Direct(Some(place)), Some(waiting)) => {
                let _ = waiting.place.set(place);
                (None, None)
            }
            (Reservation::Direct(place), _) => (None, place),
        };
        Self {
            body,
            watch,
            transfer,
            _place: place,
            pending,
            lease,
            is_refusal,
            guard,
            reading: Reading::Open,
            under_way: false,
            error: None,
        }
    }

    pub(super) fn is_refusal(&self) -> bool {
        self.is_refusal
    }

    /// Nobody asks for more. Everything goes back but the place of the request, which is free
    /// when this is dropped.
    fn end(&mut self) {
        if self.reading == Reading::Over {
            return;
        }
        self.guard = None;
        let complete = self.reading == Reading::Complete
            || (self.reading == Reading::Open && self.body.is_end_stream());
        self.watch.answered(complete);
        if complete {
            mem::take(&mut self.pending).answered();
            self.give_back();
        } else {
            if self.watch.waiting().is_some_and(Waiting::is_quiet) {
                mem::take(&mut self.pending).let_go();
            }
            // A connection with half a response on it is of no use.
            self.body = Answer::Text(Full::default());
            self.lease = None;
        }
        self.reading = Reading::Over;
    }

    /// An engine read all of it, and the visitor may still wait for the rest. Or it ends the
    /// request because the application or the disk was quiet. With hyper, the watch knows
    /// that.
    pub(super) fn read(self: Pin<&mut Self>, why: Why) {
        let this = self.get_mut();
        match why {
            Why::Read => this.end(),
            Why::Quiet => mem::take(&mut this.pending).let_go(),
        }
    }

    fn source(&self) -> &Answer {
        match &self.body {
            Answer::Compressed(body) => &body.source,
            body => body,
        }
    }

    /// The answer ends too early and Pitu did not cut off the request.
    fn note_cut_off(&mut self, reason: Option<Reason>) {
        mem::take(&mut self.pending).let_go();
        match (self.source(), reason) {
            (Answer::File(body), _) => body.note_cut_off(),
            (Answer::Php(body), Some(reason)) => body.note_cut_off(reason),
            (_, Some(reason)) => {
                if let Some((gateway, owner)) = self.application() {
                    gateway.application_failed(owner, reason);
                }
            }
            (_, None) => {}
        }
    }

    fn application(&self) -> Option<(&Gateway, &super::Owner)> {
        match self.source() {
            Answer::Own(body) => Some(body.origin()),
            Answer::Early(body) => Some(body.origin()),
            _ => self
                .lease
                .as_ref()
                .map(|lease| (&*lease.gateway, &lease.route.owner)),
        }
    }

    /// The application sent all of the answer, so its connection can serve another
    /// request.
    pub(super) fn give_back(&mut self) {
        self.reading = Reading::Complete;
        if let Some((gateway, owner)) = self.application() {
            gateway.answered(owner);
        }
        if let Some(lease) = self.lease.take() {
            lease.give_back();
        }
        let body = mem::replace(&mut self.body, Answer::Text(Full::default()));
        let body = match body {
            Answer::Compressed(body) => body.source,
            body => body,
        };
        if let Answer::Own(body) = body {
            body.give_back();
        }
    }

    /// The engine can send this many bytes now, so there is no use in more.
    pub(super) fn tell_room(self: Pin<&mut Self>, bytes: usize) {
        match &mut self.get_mut().body {
            Answer::Compressed(body) => body.limit_parts(bytes),
            Answer::Own(body) => body.limit_parts(bytes),
            Answer::File(body) => body.limit_parts(bytes),
            Answer::Php(body) => body.limit_parts(bytes),
            Answer::Whole(body) => body.limit_parts(bytes),
            Answer::Text(_) | Answer::Incoming(_) | Answer::Early(_) => {}
        }
    }
}

/// The next part of a body, or its end.
pub(super) type Part<B> = Option<Result<Frame<<B as Body>::Data>, <B as Body>::Error>>;

/// The next part of a body, without its trailers.
///
/// Fields after the body arrive when the decisions are made already, so nothing
/// in them may count. HTTP/1.1 and HTTP/2 lose them alike.
pub(super) fn poll_data<B: Body + Unpin>(body: &mut B, cx: &mut Context<'_>) -> Poll<Part<B>> {
    loop {
        let frame = ready!(Pin::new(&mut *body).poll_frame(cx));
        if !matches!(&frame, Some(Ok(frame)) if frame.is_trailers()) {
            return Poll::Ready(frame);
        }
    }
}

/// Give every value memory of its own.
///
/// hyper hands them out as parts of its read buffer. HTTP/2 keeps recent values
/// for as long as the connection is open, and each one would keep a whole buffer.
pub(super) fn own(headers: &mut HeaderMap) {
    for value in headers.values_mut() {
        if let Ok(copy) = HeaderValue::from_bytes(value.as_bytes()) {
            *value = copy;
        }
    }
}

/// Refuse a request of a visitor who has to wait so long.
pub(super) fn later(wait: Duration) -> Response<Answer> {
    retry_after(wait.as_secs() + 1)
}

pub(super) fn retry_after(seconds: u64) -> Response<Answer> {
    let mut response = refuse(StatusCode::TOO_MANY_REQUESTS);
    let seconds = HeaderValue::from(seconds);
    response.headers_mut().insert(header::RETRY_AFTER, seconds);
    response
}

/// Refuse a request and close its connection. What follows on the connection
/// may be the rest of the refused request.
pub(super) fn refuse(code: StatusCode) -> Response<Answer> {
    let mut response = status(code);
    let close = HeaderValue::from_static("close");
    response.headers_mut().insert(header::CONNECTION, close);
    response
}

pub(super) fn status(code: StatusCode) -> Response<Answer> {
    short(code).map(|text| Answer::Text(Full::from(text)))
}

/// The text of an answer of Pitu itself. The engine for visitors uses it too.
pub(super) fn short(code: StatusCode) -> Response<Bytes> {
    let mut response = Response::new(Bytes::from(format!("{code}\n")));
    *response.status_mut() = code;
    let plain = HeaderValue::from_static("text/plain; charset=utf-8");
    response.headers_mut().insert(header::CONTENT_TYPE, plain);
    response
}

pub(super) fn maintenance(seconds: u32, page: Option<Bytes>) -> Response<Answer> {
    let mut response = status(StatusCode::SERVICE_UNAVAILABLE);
    if let Some(page) = page {
        *response.body_mut() = Answer::Text(Full::from(page));
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    let headers = response.headers_mut();
    headers.insert(header::RETRY_AFTER, seconds.into());
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Make an answer fit its request: `HEAD` or not, and alone on its connection or one of `many`.
pub(super) fn fit(
    response: &mut Response<Answer>,
    headers: Option<crate::response::Headers<'_>>,
    is_head: bool,
    many: bool,
) {
    if let Some(headers) = headers {
        headers.apply(response);
    }
    if many {
        // Only this request was refused, and not the connection.
        response.headers_mut().remove(header::CONNECTION);
    }
    // These answers cannot carry even a zero length, whichever engine writes them.
    if response.status().is_informational() || response.status() == StatusCode::NO_CONTENT {
        response.headers_mut().remove(header::CONTENT_LENGTH);
        return;
    }
    // hyper sends over HTTP/2 whatever it gets, also after HEAD.
    let Answer::Text(text) = response.body_mut() else {
        return;
    };
    if !is_head {
        return;
    }
    let length = text.size_hint().exact().filter(|&length| length > 0);
    *text = Full::default();
    if let Some(length) = length {
        let known = response.headers_mut().entry(header::CONTENT_LENGTH);
        known.or_insert_with(|| length.into());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_reset_content_answer_from_the_application() {
        use http_body_util::BodyExt;

        let mut response =
            metrics::incoming(b"HTTP/1.1 205 Reset Content\r\nContent-Length: 3\r\n\r\nabc").await;
        fit(&mut response, None, false, false);
        assert_eq!(response.status(), StatusCode::RESET_CONTENT);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        // Known difference from 15.3.6. The application can still send content here.
        assert_eq!(bytes, "abc");
    }

    #[tokio::test]
    async fn an_upgrade_required_answer_from_the_application() {
        let mut response = metrics::incoming(
            b"HTTP/1.1 426 Upgrade Required\r\nConnection: Upgrade\r\nUpgrade: h2c\r\nContent-Length: 0\r\n\r\n",
        )
        .await;
        crate::forwarding::strip_hop_by_hop(response.headers_mut());
        fit(&mut response, None, false, false);
        assert_eq!(response.status(), StatusCode::UPGRADE_REQUIRED);
        // Known difference from 15.5.22. Pitu cannot offer the application's protocol.
        assert!(!response.headers().contains_key(header::UPGRADE));
        assert!(!response.headers().contains_key(header::CONNECTION));
    }

    #[tokio::test]
    async fn a_method_refusal_carries_only_the_allow_the_application_supplied() {
        for (answer, allow) in [
            (
                &b"HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD\r\nContent-Length: 0\r\n\r\n"[..],
                Some("GET, HEAD"),
            ),
            (b"HTTP/1.1 405 Method Not Allowed\r\nAllow:\r\nContent-Length: 0\r\n\r\n", Some("")),
            (b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n", None),
        ] {
            let mut response = metrics::incoming(answer).await;
            crate::forwarding::strip_hop_by_hop(response.headers_mut());
            fit(&mut response, None, false, false);
            assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
            let supplied = response.headers().get(header::ALLOW);
            assert_eq!(supplied.map(|v| v.to_str().unwrap()), allow);
        }
    }

    #[test]
    fn a_switch_or_no_content_never_announces_a_length() {
        for code in [StatusCode::SWITCHING_PROTOCOLS, StatusCode::NO_CONTENT] {
            for length in ["0", "123"] {
                for many in [false, true] {
                    let mut response = Response::builder()
                        .status(code)
                        .header(header::CONTENT_LENGTH, length)
                        .body(Answer::Text(Full::default()))
                        .unwrap();
                    fit(&mut response, None, false, many);
                    assert!(
                        !response.headers().contains_key(header::CONTENT_LENGTH),
                        "{code}"
                    );
                }
            }
        }
    }

    #[test]
    fn whoever_has_to_wait_hears_for_how_long() {
        for (wait, expected) in [
            (0, "1"),
            (100, "1"),
            (999, "1"),
            (1_000, "2"),
            (9_900, "10"),
        ] {
            let response = later(Duration::from_millis(wait));
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()[header::RETRY_AFTER], expected);
        }
    }
}

#[cfg(test)]
mod metrics;
