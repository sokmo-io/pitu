//! The body of a request on its way to the application: how large and how slow it may be.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use http::header::{self, HeaderValue};
use http::{Method, Request, Uri, Version};
use hyper::body::{Body, Bytes, Frame, SizeHint};
use tokio::time::Instant;

use super::BoxError;
use super::reply::poll_data;
use super::transfer::{Cut, Transfer};
use super::visitor::Arriving;
use crate::config::Limits;
use crate::limits::Pace;
use crate::streams::Uploading;
use crate::watch::{Alarm, Watch};

/// A request body that is measured on its way to the application.
pub(super) struct Upload<B> {
    body: B,
    /// Bytes that may still follow.
    left: u64,
    pace: Pace,
    alarm: Alarm,
    pub(super) transfer: Arc<Transfer>,
    watch: Arc<Watch>,
    /// The number of the request, until the end of the body arrives.
    open: Option<u32>,
    _uploading: Option<Uploading>,
}

impl<B> Upload<B> {
    /// The whole body arrived.
    fn end(&mut self) {
        if let Some(request) = self.open.take() {
            self.watch.upload_ended(request, true);
        }
    }

    fn cut(&self, reason: Cut) -> BoxError {
        let _ = self.transfer.cut.set(reason);
        // The application can keep the failed body after the read is over.
        self.transfer.progress().waiting = None;
        format!("the request body was cut off: {reason:?}").into()
    }
}

impl<B: Body<Data = Bytes> + Unpin> Body for Upload<B> {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        let Poll::Ready(frame) = poll_data(&mut this.body, cx) else {
            let deadline = || this.transfer.starved(&this.watch, &this.pace);
            loop {
                ready!(this.alarm.poll(cx, deadline()));
                // Nobody was slow while the clock stood still.
                if deadline() <= Instant::now() {
                    return Poll::Ready(Some(Err(this.cut(Cut::TooSlow))));
                }
            }
        };
        if frame.is_none() {
            // The application has to take the last chunk too.
            this.transfer.moved();
        }
        let frame = match frame {
            Some(Ok(frame)) => frame,
            Some(Err(_)) => return Poll::Ready(Some(Err(this.cut(Cut::Unreadable)))),
            None => {
                // The end of a chunked body comes after its last part.
                this.end();
                return Poll::Ready(None);
            }
        };
        let bytes = frame.data_ref().map_or(0, Bytes::len);
        let size = u64::try_from(bytes).unwrap_or(u64::MAX);
        let Some(left) = this.left.checked_sub(size) else {
            return Poll::Ready(Some(Err(this.cut(Cut::TooLarge))));
        };
        let read = this.transfer.progress().waiting.take();
        this.watch.arrived(read, &mut this.pace, bytes);
        this.left = left;
        this.transfer.moved();
        this.watch.body_received();
        if this.body.is_end_stream() {
            this.end();
        }
        Poll::Ready(Some(Ok(frame)))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl<B> Drop for Upload<B> {
    fn drop(&mut self) {
        // Charge the last pending read before closing the last upload clears the debt.
        self.transfer.finish();
        if let Some(request) = self.open {
            self.watch.upload_ended(request, false);
        }
    }
}

/// Prepare a request for the application of a site.
pub(super) fn prepare(mut request: Request<Arriving>) -> Request<Arriving> {
    // The target of most requests is a path already.
    if request.uri().authority().is_some() || request.uri().scheme().is_some() {
        let path = request.uri().path_and_query().cloned();
        *request.uri_mut() = path.map_or_else(|| Uri::from_static("/"), Uri::from);
    }
    *request.version_mut() = Version::HTTP_11;
    // Some applications answer 411 without it. See RFC 9110, section 8.6.
    if matches!(
        *request.method(),
        Method::POST | Method::PUT | Method::PATCH
    ) && request.body().is_end_stream()
        && !request.headers().contains_key(header::CONTENT_LENGTH)
    {
        let nothing = HeaderValue::from_static("0");
        request
            .headers_mut()
            .insert(header::CONTENT_LENGTH, nothing);
    }
    request
}

pub(super) fn upload(
    request: Request<Arriving>,
    limits: &Limits,
    watch: &Arc<Watch>,
    transfer: Arc<Transfer>,
    uploading: Option<Uploading>,
) -> Request<Upload<Arriving>> {
    let is_open = !request.body().is_end_stream();
    let open = is_open.then(|| watch.upload_began());
    if let Some(waiting) = watch.waiting() {
        waiting.passed_on_by(&transfer);
    }
    request.map(|body| Upload {
        body,
        left: limits.body_bytes(),
        pace: Pace::default(),
        alarm: Alarm::default(),
        transfer,
        watch: Arc::clone(watch),
        open,
        _uploading: uploading,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use std::convert::Infallible;
    use std::time::Duration;

    use http_body_util::BodyExt;
    use tokio::time::sleep;

    use super::*;
    use crate::config::Server as Settings;
    use crate::watch::Uploads;

    const SECOND: Duration = Duration::from_secs(1);

    /// A client that sends `size` bytes every `pause`, on schedule.
    pub(in crate::server) struct Trickle {
        pub(in crate::server) size: usize,
        pub(in crate::server) pause: Duration,
        pub(in crate::server) next: Pin<Box<tokio::time::Sleep>>,
        pub(in crate::server) left: usize,
        /// The end comes a pause after the last part.
        pub(in crate::server) ends_late: bool,
    }

    impl Trickle {
        pub(in crate::server) fn new(size: usize, pause: Duration, parts: usize) -> Self {
            Self {
                size,
                pause,
                next: Box::pin(sleep(pause)),
                left: parts,
                ends_late: false,
            }
        }
    }

    impl Body for Trickle {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            if self.left == 0 {
                if self.ends_late {
                    ready!(self.next.as_mut().poll(cx));
                }
                return Poll::Ready(None);
            }
            ready!(self.next.as_mut().poll(cx));
            // From the schedule and not from now, so that rounding of the
            // timer does not add up.
            let next = self.next.deadline() + self.pause;
            self.next.as_mut().reset(next);
            self.left -= 1;
            let part = Bytes::from(vec![b'.'; self.size]);
            Poll::Ready(Some(Ok(Frame::data(part))))
        }

        fn is_end_stream(&self) -> bool {
            self.left == 0 && !self.ends_late
        }
    }

    pub(in crate::server) fn upload<B>(body: B, limit: u64) -> Upload<B> {
        Upload {
            body,
            left: limit,
            pace: Pace::default(),
            alarm: Alarm::default(),
            transfer: Arc::new(Transfer::new(None)),
            watch: Arc::new(Watch::new(&Settings::default())),
            open: Some(0),
            _uploading: None,
        }
    }

    /// Forward a whole body. Returns the bytes that got through and why it
    /// was cut off.
    pub(super) async fn forward(mut upload: Upload<Trickle>) -> (usize, Option<Cut>) {
        let mut bytes = 0;
        while let Some(frame) = upload.frame().await {
            let Ok(frame) = frame else { break };
            bytes += frame.data_ref().map_or(0, Bytes::len);
        }
        (bytes, upload.transfer.cut())
    }

    #[tokio::test(start_paused = true)]
    async fn one_byte_at_a_time_passes_just_above_the_lowest_rate_only() {
        const PARTS: usize = 300_000;
        let start = Instant::now();
        let above = Trickle::new(1, Duration::from_micros(1_900), PARTS);
        assert_eq!(forward(upload(above, u64::MAX)).await, (PARTS, None));
        assert!(start.elapsed() > SECOND * 500);

        let start = Instant::now();
        let below = Trickle::new(1, Duration::from_micros(2_100), PARTS);
        let (bytes, cut) = forward(upload(below, u64::MAX)).await;
        assert_eq!(cut, Some(Cut::TooSlow));
        assert!((190_000..210_000).contains(&bytes), "{bytes}");
        // It loses 0.1 ms per byte, so 20 seconds last for 420.
        assert!(start.elapsed() < SECOND * 430, "{:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_client_is_cut_off_after_the_grace() {
        for received in [0, 1 << 20] {
            let start = Instant::now();
            let mut body = upload(Trickle::new(1, SECOND * 3600, 1), u64::MAX);
            // However fast the start was.
            body.pace.arrived(Duration::ZERO, received);
            assert_eq!(forward(body).await, (0, Some(Cut::TooSlow)));
            assert_eq!(start.elapsed().as_secs(), 20);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_was_held_up_has_the_same_time_after_that() {
        // Nobody may send for 30 seconds. The grace is 20 seconds without them.
        for (first, second, expected, end) in [
            (49, 0, None, 49),
            (60, 0, Some(Cut::TooSlow), 50),
            (35, 14, None, 49),
            (35, 16, Some(Cut::TooSlow), 50),
        ] {
            let uploads = Arc::new(Uploads::default());
            let body = Trickle {
                next: Box::pin(sleep(SECOND * first)),
                ..Trickle::new(1, SECOND * second, 2)
            };
            let mut body = upload(body, u64::MAX);
            let watch = Watch::of_request(&Settings::default(), Arc::clone(&uploads));
            body.open = Some(watch.upload_began());
            body.watch = Arc::new(watch);
            let start = Instant::now();
            uploads.set_held(true);
            let opening = async {
                sleep(SECOND * 30).await;
                uploads.set_held(false);
            };
            let ((_, cut), ()) = tokio::join!(forward(body), opening);
            assert_eq!(cut, expected, "{first} {second}");
            assert_eq!(start.elapsed().as_secs(), end, "{first} {second}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_upload_that_nobody_passes_on_is_over() {
        let mut body = upload(Trickle::new(1, SECOND, 2), u64::MAX);
        let watch = Arc::clone(&body.watch);
        watch.asked(true, &Settings::default());
        body.open = Some(watch.upload_began());
        watch.answering(SECOND * 60);
        watch.answered(true);
        // As long as the upload goes on, the time without a request does not begin.
        let first = watch.deadline();
        sleep(SECOND).await;
        assert_ne!(watch.deadline(), first);
        drop(body);
        let end = watch.deadline();
        assert!(end.is_some());
        sleep(SECOND).await;
        assert_eq!(watch.deadline(), end);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_application_is_not_held_against_the_client() {
        let mut body = upload(Trickle::new(1, SECOND, 100), u64::MAX);
        for _ in 0..50 {
            // The client sent this part long before anyone asked for it.
            sleep(SECOND * 600).await;
            assert!(body.frame().await.unwrap().is_ok());
        }
        assert_eq!(body.transfer.cut(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_passes_up_to_its_limit_and_not_a_byte_more() {
        for (size, parts, limit, expected) in [
            (10, 10, 100, (100, None)),
            (10, 11, 100, (100, Some(Cut::TooLarge))),
            (100, 1, 99, (0, Some(Cut::TooLarge))),
            (1, 1, 0, (0, Some(Cut::TooLarge))),
        ] {
            let body = Trickle::new(size, Duration::from_millis(1), parts);
            assert_eq!(forward(upload(body, limit)).await, expected);
        }
    }
}

#[cfg(test)]
mod shared;
