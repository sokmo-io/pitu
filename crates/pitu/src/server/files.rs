//! Answers from the public folder of a site.
//!
//! One piece of work on a [`Disk`](crate::disk::Disk) looks for the file, decides about it and
//! reads its first part. Most files end there. The next part of a larger one is read when the
//! engine has passed on the last, so a slow visitor holds one part and not the file.

use std::fs::File;
use std::io::{self, ErrorKind};
use std::os::unix::fs::FileExt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use http::Response;
use http::request::Parts;
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, SizeHint};

use super::{ANSWER_BUFFER, Answer, BoxError, FIRST_PART, Gateway, Owner, amount, status};
use crate::config::Site;
use crate::disk::Work;
use crate::failures::Reason;
use crate::files::answer::{self, Facts, Head};
use crate::files::folder::{Folder, facts};
use crate::files::path::Wanted;
use crate::files::{self, Question};
use crate::live::Revision;
use crate::load::Taken;
use crate::room;

/// How long a request waits for the disk to say what there is. After that, the application
/// gets it.
const LONGEST_LOOK: Duration = Duration::from_secs(5);

/// An open file, which counts for as long as it is one.
struct Source {
    file: File,
    facts: Facts,
    _place: Taken,
}

impl Source {
    /// Read exactly these bytes. A file that became shorter is an error.
    fn read(&self, at: u64, size: usize) -> io::Result<Bytes> {
        let mut bytes = vec![0; size];
        self.file.read_exact_at(&mut bytes, at)?;
        Ok(bytes.into())
    }

    /// Make sure that nobody wrote into the file since it was opened. The time at which anything
    /// changed says less, because it is another one when the release is deleted.
    fn check(&self) -> io::Result<()> {
        let now = facts(&self.file.metadata()?);
        if (now.length, now.written) == (self.facts.length, self.facts.written) {
            Ok(())
        } else {
            Err(io::Error::other("somebody wrote into the file"))
        }
    }
}

/// What the disk found.
struct Found {
    head: Head,
    first: Bytes,
    /// Absent if the first part was all of it.
    rest: Option<Source>,
}

/// Look for a file and read its first part, of at most `part` bytes.
fn look(
    folder: &Folder,
    wanted: &Wanted,
    question: &Question,
    part: usize,
    place: Taken,
) -> io::Result<Option<Found>> {
    let Some((file, facts)) = folder.file(wanted)? else {
        return Ok(None);
    };
    let head = answer::head(wanted, question, &facts);
    let source = Source {
        file,
        facts,
        _place: place,
    };
    let length = head.bytes.end - head.bytes.start;
    let size = usize::try_from(length).unwrap_or(usize::MAX).min(part);
    let first = source.read(head.bytes.start, size)?;
    let is_all = u64::try_from(size).unwrap_or(u64::MAX) == length;
    Ok(Some(Found {
        head,
        first,
        rest: (!is_all).then_some(source),
    }))
}

/// Why the application gets a request for a file that is there.
fn reason(error: &io::Error) -> Reason {
    if error.kind() == ErrorKind::PermissionDenied {
        Reason::FileRefused
    } else {
        Reason::FileUnread
    }
}

impl Gateway {
    /// Answer with a file of the site, unless there is none for this request. See
    /// [`wanted`](files::wanted) for `more`.
    pub(super) async fn file(
        self: &Arc<Self>,
        revision: &Revision,
        site: &Site,
        request: &Parts,
        more: bool,
        many: bool,
    ) -> Option<Response<Answer>> {
        // A site without a folder pays for nothing else.
        site.public.as_ref()?;
        let wanted = files::wanted(request, more, site.storage.is_some())?;
        let folder = Arc::clone(revision.folders().of(site)?.holding(&wanted)?);
        // On the heap, or every request would keep room for a file.
        Box::pin(self.found(site, request, (folder, wanted), many)).await
    }

    /// Answer with this file, if it is there. If Pitu cannot read it, the log says so and the
    /// application gets the request too.
    async fn found(
        self: &Arc<Self>,
        site: &Site,
        request: &Parts,
        (folder, wanted): (Arc<Folder>, Wanted),
        many: bool,
    ) -> Option<Response<Answer>> {
        let question = Question::new(&request.method, &request.headers);
        let asked = Arc::new((folder, wanted, question));
        let part = if many { FIRST_PART } else { ANSWER_BUFFER };
        let take = || self.load.files.take(usize::MAX);
        // It counts before Pitu looks whether there is room, or many at once would not see
        // each other.
        let mut first = take();
        let open = || {
            let place = first.take().or_else(take);
            let asked = Arc::clone(&asked);
            async move {
                let place = place.ok_or(io::Error::other("too many open files"))?;
                let work = move || {
                    let (folder, wanted, question) = &*asked;
                    look(folder, wanted, question, part, place)
                };
                self.disk.begin(work)?.await?
            }
        };
        // Like a connection to an application, it needs a file of the system.
        let make_room = || Box::pin(self.make_room());
        let found = room::with_room(LONGEST_LOOK, self.is_full(), open, make_room).await;
        let found = match found {
            Ok(Ok(found)) => found?,
            Ok(Err(error)) => {
                self.log.failed(&Owner::new(site), reason(&error));
                return None;
            }
            Err(_) => {
                self.log.failed(&Owner::new(site), Reason::FileSlow);
                return None;
            }
        };
        let Found { head, first, rest } = found;
        let code = head.status;
        let mut response = if code.is_client_error() {
            status(code)
        } else {
            let body = match rest {
                None => Answer::Text(Full::from(first)),
                Some(source) => Answer::File(Box::new(Sending {
                    at: head.bytes.start + length(&first),
                    end: head.bytes.end,
                    first: Some(first),
                    source: Arc::new(source),
                    part,
                    reading: None,
                    gateway: Arc::clone(self),
                    owner: Owner::new(site),
                })),
            };
            let mut response = Response::new(body);
            *response.status_mut() = code;
            response
        };
        response.headers_mut().extend(head.headers);
        Some(response)
    }

    /// The files that are open for visitors and the connections to applications share the
    /// room that the configuration leaves.
    pub(super) fn is_full(&self) -> bool {
        let open = self.load.upstreams.count() + self.load.files.count();
        open > amount(self.view.current().server().connections())
    }
}

fn length(bytes: &Bytes) -> u64 {
    u64::try_from(bytes.len()).unwrap_or(u64::MAX)
}

/// A file on its way to a visitor, one part after the other.
pub(super) struct Sending {
    first: Option<Bytes>,
    source: Arc<Source>,
    /// The next byte to read, and the one after the last.
    at: u64,
    end: u64,
    /// The most that is read at once.
    part: usize,
    reading: Option<Work<io::Result<Bytes>>>,
    gateway: Arc<Gateway>,
    owner: Owner,
}

impl Sending {
    /// The engine can send this many bytes now. Each part costs a turn on another thread, so
    /// very small ones are not worth it.
    pub(super) fn limit_parts(&mut self, bytes: usize) {
        self.part = bytes.clamp(FIRST_PART, ANSWER_BUFFER);
    }

    /// The file changed or could not be read, and the visitor has its head already.
    pub(super) fn note_cut_off(&self) {
        self.gateway.log.failed(&self.owner, Reason::FileCut);
    }

    fn next(&self) -> io::Result<Work<io::Result<Bytes>>> {
        let left = usize::try_from(self.end - self.at).unwrap_or(usize::MAX);
        let (at, size) = (self.at, left.min(self.part));
        let source = Arc::clone(&self.source);
        self.gateway.disk.go_on(move || {
            let bytes = source.read(at, size)?;
            // Without this part, no visitor takes a mixture of two versions for a file.
            if size == left {
                source.check()?;
            }
            Ok(bytes)
        })
    }
}

impl Body for Sending {
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let this = self.get_mut();
        if let Some(first) = this.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }
        if this.at >= this.end {
            return Poll::Ready(None);
        }
        let mut reading = match this.reading.take() {
            Some(reading) => reading,
            None => this.next()?,
        };
        let Poll::Ready(read) = Pin::new(&mut reading).poll(cx) else {
            this.reading = Some(reading);
            return Poll::Pending;
        };
        let bytes = read??;
        this.at += length(&bytes);
        Poll::Ready(Some(Ok(Frame::data(bytes))))
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_none() && self.at >= self.end
    }

    fn size_hint(&self) -> SizeHint {
        let first = self.first.as_ref().map_or(0, length);
        SizeHint::with_exact(first + (self.end - self.at))
    }
}
