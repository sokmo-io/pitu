//! The bodies of requests to PHP, before PHP hears of them. [RFC 0009] has the reasons.
//!
//! A small body waits in memory and a larger one in a file. So a slow visitor holds no process,
//! and one who leaves never starts a script.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md#uploads

use std::future::poll_fn;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::body::{Body, Bytes, Frame, SizeHint};
use tokio::time::{Timeout, timeout};

use super::php::{TOGETHER, counted, length};
use super::{Arriving, BoxError, Failure, Gateway, Upload, seconds};
use crate::config::{Limits, Site};
use crate::disk::Work;
use crate::failures::Reason;
use crate::limits::lacks_files;
use crate::load::{Gauge, Held};
use crate::room;
use crate::uploads::{Fault, Stored};
use crate::watch::Watch;

/// So much of a body waits in memory. It is also how much goes to the disk and back at once.
const IN_MEMORY: usize = 64 * 1024;

/// The disk has this long for each part, or less where a site gives its streams less. A visitor
/// waits for it, and later a process of PHP does.
const FOR_DISK: Duration = Duration::from_secs(30);

pub(super) fn for_disk(limits: &Limits) -> Duration {
    seconds(limits.stream_idle_seconds).min(FOR_DISK)
}

/// A whole body.
pub(super) struct Collected {
    /// Its first part, or all of it.
    pub(super) ready: Bytes,
    pub(super) rest: Option<Rest>,
    pub(super) length: u64,
}

/// What of a body is on the disk and not in memory yet.
pub(super) struct Rest {
    stored: Arc<Stored>,
    /// The next byte to read.
    at: u64,
    reading: Option<Pin<Box<Timeout<Reading>>>>,
    /// The disk has this long for each part, whatever PHP does meanwhile.
    limit: Duration,
    /// Counts what waits in memory.
    waiting: Arc<Gauge>,
}

/// A part on its way from the disk, and what it counts for.
type Reading = Work<io::Result<(Vec<u8>, Held)>>;

impl Rest {
    fn next(&self) -> io::Result<Pin<Box<Timeout<Reading>>>> {
        let (at, stored) = (self.at, Arc::clone(&self.stored));
        let left = usize::try_from(stored.length() - at).unwrap_or(usize::MAX);
        let size = left.min(IN_MEMORY);
        // It counts from here on, because it can wait for this task when it is read.
        let held = self.waiting.hold(size);
        let disk = self.stored.disk();
        let reading = disk.go_on(move || Ok((stored.read(at, size)?, held)))?;
        Ok(Box::pin(timeout(self.limit, reading)))
    }
}

impl Body for Rest {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if this.at >= this.stored.length() {
            return Poll::Ready(None);
        }
        let mut reading = match this.reading.take() {
            Some(reading) => reading,
            None => this.next()?,
        };
        let Poll::Ready(read) = reading.as_mut().poll(cx) else {
            this.reading = Some(reading);
            return Poll::Pending;
        };
        let (part, held) = read???;
        let part = Bytes::from(part);
        this.at += length(&part);
        Poll::Ready(Some(Ok(Frame::data(counted(part, held)))))
    }

    fn is_end_stream(&self) -> bool {
        self.at >= self.stored.length()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.stored.length() - self.at)
    }
}

/// Why a body has no place on the disk, for the log.
fn reason(fault: &Fault) -> Reason {
    match fault {
        Fault::Full => Reason::DiskFull,
        Fault::OfVisitor => Reason::DiskOfVisitor,
        Fault::Disk(_) => Reason::NotSaved,
    }
}

/// The part of a body that is in memory, and what it counts for.
struct Part {
    bytes: Vec<u8>,
    held: Held,
}

impl Part {
    fn add(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        self.held.set(self.bytes.len());
    }
}

impl Gateway {
    /// Wait for all of a body, and for the end of the request after it. Over HTTP/2 all bytes
    /// can be there before that, and one more would make the request malformed.
    pub(super) async fn collect(
        &self,
        mut body: Upload<Arriving>,
        site: &Site,
        watch: &Watch,
    ) -> Result<Collected, Failure> {
        let announced = body.size_hint().exact();
        let is_large = announced.is_some_and(|length| length > IN_MEMORY as u64);
        let waiting = &self.load.for_php;
        let (mut ready, mut held) = (Bytes::new(), None::<Held>);
        let mut is_over = body.is_end_stream();
        while !is_over {
            let is_all = announced == Some(length(&ready));
            let is_full = !ready.is_empty() && !is_all && waiting.count() >= TOGETHER;
            if ready.len() > IN_MEMORY || (is_full && is_large) {
                // On the heap, because few requests need this.
                let first = (ready, held);
                return Box::pin(self.save(body, first, announced, site, watch)).await;
            }
            let transfer = Arc::clone(&body.transfer);
            // A slow visitor has a limit in the body. This one is for a visitor who may not send.
            let frame = tokio::select! {
                biased;
                frame = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)) => frame,
                // hyper needs one turn to pass on what it has already.
                () = tokio::task::yield_now(), if is_full => {
                    return Err(Failure::Application(Reason::NoRoom));
                }
                failure = transfer.overdue(&site.limits, watch) => return Err(failure),
            };
            let part = match frame.transpose() {
                Ok(Some(frame)) => frame.into_data().unwrap_or_default(),
                Ok(None) => {
                    is_over = true;
                    continue;
                }
                Err(_) => return Err(transfer.broken(Reason::NotSent)),
            };
            if ready.is_empty() {
                ready = part;
            } else if !part.is_empty() {
                let mut both = ready
                    .try_into_mut()
                    .unwrap_or_else(|part| (&part[..]).into());
                both.extend_from_slice(&part);
                ready = both.freeze();
            }
            match &mut held {
                Some(held) => held.set(ready.len()),
                held => *held = Some(waiting.hold(ready.len())),
            }
        }
        let length = length(&ready);
        let ready = match held {
            Some(held) => counted(ready, held),
            None => ready,
        };
        Ok(Collected {
            ready,
            rest: None,
            length,
        })
    }

    /// Write a body to the disk while it arrives, with the `first` part that is here already.
    async fn save(
        &self,
        mut body: Upload<Arriving>,
        (first, held): (Bytes, Option<Held>),
        announced: Option<u64>,
        site: &Site,
        watch: &Watch,
    ) -> Result<Collected, Failure> {
        let transfer = Arc::clone(&body.transfer);
        let limit = for_disk(&site.limits);
        let waiting = &self.load.for_php;
        let mut part = Part {
            bytes: first.into(),
            held: held.unwrap_or_else(|| waiting.hold(0)),
        };
        let mut stored = self.begin(&body, limit).await?;
        let mut expected = announced;
        // Nobody asks an engine again after this.
        let mut is_over = false;
        loop {
            let written = self.on_disk(limit, move || {
                let written = match expected {
                    // Before the visitor sends all of it for nothing.
                    Some(length) => stored.expect(length),
                    None => Ok(()),
                };
                let written = written.and_then(|()| stored.add(&part.bytes));
                // The memory is free as soon as the disk has it.
                drop(part);
                written.map(|()| stored)
            });
            let written = written.await?;
            stored = written.map_err(|fault| Failure::Application(reason(&fault)))?;
            expected = None;
            // The time that the disk took is not the visitor's.
            transfer.moved();
            part = Part {
                bytes: Vec::new(),
                held: waiting.hold(0),
            };
            if is_over {
                break;
            }
            // Many small parts go to the disk together, unless the memory is scarce.
            while !is_over
                && part.bytes.len() < IN_MEMORY
                && (part.bytes.is_empty() || waiting.count() < TOGETHER)
            {
                let frame = tokio::select! {
                    biased;
                    frame = poll_fn(|cx| Pin::new(&mut body).poll_frame(cx)) => frame,
                    failure = transfer.overdue(&site.limits, watch) => return Err(failure),
                };
                match frame.transpose() {
                    Ok(Some(frame)) => part.add(&frame.into_data().unwrap_or_default()),
                    Ok(None) => is_over = true,
                    Err(_) => return Err(transfer.broken(Reason::NotSent)),
                }
            }
        }
        drop(body);
        self.read_back(stored, limit).await
    }

    /// Make the file for a body.
    async fn begin(&self, body: &Upload<Arriving>, limit: Duration) -> Result<Stored, Failure> {
        let take = || self.load.files.take(usize::MAX);
        // It counts before Pitu looks whether there is room, as for a file of a site.
        let mut first = take();
        let open = || {
            let (uploads, visitor) = (Arc::clone(&self.uploads), body.transfer.visitor());
            let place = first.take().or_else(take);
            async move {
                let place = place.ok_or(io::Error::other("too many open files"))?;
                let begin = {
                    let uploads = Arc::clone(&uploads);
                    move || uploads.begin(visitor.as_ref(), place)
                };
                uploads.disk().begin(begin)?.await?
            }
        };
        // Like a connection to an application, it needs a file of the system.
        let make_room = || Box::pin(self.make_room());
        match room::with_room(limit, self.is_full(), open, make_room).await {
            Ok(Ok(stored)) => Ok(stored),
            Ok(Err(error)) if lacks_files(&error) => Err(Failure::Application(Reason::NoFile)),
            Ok(Err(error)) => Err(Failure::Application(reason(&error.into()))),
            Err(_) => Err(Failure::Application(Reason::NotSaved)),
        }
    }

    /// Get the first part of a body that is all there, so that it can leave with the head.
    async fn read_back(&self, stored: Stored, limit: Duration) -> Result<Collected, Failure> {
        let length = stored.length();
        let size = usize::try_from(length).unwrap_or(usize::MAX).min(IN_MEMORY);
        let waiting = Arc::clone(&self.load.for_php);
        let held = waiting.hold(size);
        let read = self.on_disk(limit, move || {
            stored.read(0, size).map(|first| (stored, first))
        });
        let read = read.await?;
        let (stored, first) = read.map_err(|_| Failure::Application(Reason::NotSaved))?;
        let rest = Rest {
            stored: Arc::new(stored),
            at: size as u64,
            reading: None,
            limit,
            waiting,
        };
        Ok(Collected {
            ready: counted(first.into(), held),
            rest: (!rest.is_end_stream()).then_some(rest),
            length,
        })
    }

    /// Let a thread do something with the disk of the uploads, for at most `limit`.
    async fn on_disk<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Failure> {
        let failed = |_| Failure::Application(Reason::NotSaved);
        let work = self.uploads.disk().go_on(work).map_err(failed)?;
        let done = timeout(limit, work).await;
        done.map_err(|_| Failure::Application(Reason::NotSaved))?
            .map_err(failed)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::mpsc::channel;

    use tokio::time::Instant;

    use super::*;
    use crate::uploads::Store;

    /// PHP can be at any point of its answer then.
    #[tokio::test(start_paused = true)]
    async fn each_part_from_the_disk_has_a_limit_and_counts_from_the_start() {
        let path = std::env::temp_dir().join(format!("pitu-rest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let uploads = Arc::new(Store::new(path.clone()));
        let place = Arc::new(Gauge::default()).take(1).unwrap();
        let mut stored = uploads.begin(None, place).unwrap();
        stored.add(&vec![b'x'; 100_000]).unwrap();
        let waiting = Arc::new(Gauge::default());
        let mut rest = Rest {
            stored: Arc::new(stored),
            at: 0,
            reading: None,
            limit: FOR_DISK,
            waiting: Arc::clone(&waiting),
        };
        let gates: Vec<_> = (0..4)
            .map(|_| {
                let (open, gate) = channel::<()>();
                let held = uploads.disk().go_on(move || gate.recv());
                (open, held.unwrap())
            })
            .collect();
        let start = Instant::now();
        let mut next = Box::pin(poll_fn(|cx| Pin::new(&mut rest).poll_frame(cx)));
        assert!(timeout(Duration::from_secs(29), &mut next).await.is_err());
        assert_eq!(waiting.count(), IN_MEMORY);
        assert!(next.await.unwrap().is_err());
        assert_eq!(start.elapsed(), FOR_DISK);
        assert_eq!(waiting.count(), 0);
        drop((gates, rest));
        fs::remove_dir_all(path).unwrap();
    }
}
