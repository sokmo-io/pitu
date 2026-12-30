//! Answers from the public folder of a site.
//!
//! One piece of work on a [`Disk`](crate::disk::Disk) looks for the file, decides about it and
//! uses or fills a shared copy, or reads the first part. For a streamed file the next part
//! waits until the engine has passed on the last.

mod builds;
pub(super) use builds::Builds;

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

use super::gzip::{Copies, CopyOf};
use super::{ANSWER_BUFFER, Answer, BoxError, FIRST_PART, Gateway, Owner, amount, status};
use crate::compression::{Encoding, Offer, Sibling, Weights};
use crate::config::Site;
use crate::disk::Work;
use crate::failures::Reason;
use crate::files::answer::{self, Facts, Head};
use crate::files::folder::{Folder, facts};
use crate::files::path::Wanted;
use crate::files::{self, Question};
use crate::live::Revision;
use crate::load::{Load, Taken};
use crate::room;

/// How long a request waits for the disk to say what there is. After that, the application
/// gets it.
const LONGEST_LOOK: Duration = Duration::from_secs(5);
/// So often a file is read again because somebody writes into it.
const MOST_TRIES: usize = 3;

#[cfg(test)]
thread_local! {
    pub(super) static READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// An open file, which counts for as long as it is one.
struct Source {
    file: File,
    facts: Facts,
    _place: Taken,
}

impl Source {
    /// Read exactly these bytes. A file that became shorter is an error.
    fn read(&self, at: u64, size: usize) -> io::Result<Bytes> {
        #[cfg(test)]
        READS.set(READS.get() + 1);
        let mut bytes = vec![0; size];
        self.file.read_exact_at(&mut bytes, at)?;
        Ok(bytes.into())
    }

    fn first_part(self, part: usize) -> Option<(Content, u64)> {
        let length = self.facts.length;
        let size = usize::try_from(length).unwrap_or(usize::MAX).min(part);
        let first = self.read(0, size).ok()?;
        self.check(&facts(&self.file.metadata().ok()?)).ok()?;
        let rest = (u64::try_from(size).ok()? < length).then_some(self);
        Some((
            Content::File {
                first,
                rest,
                compress: None,
            },
            length,
        ))
    }

    /// Whether nobody wrote into the file since its facts were read. The time at which anything
    /// changed says less, because it is another one when the release is deleted.
    fn is_as(&self, now: &Facts) -> bool {
        (now.length, now.written) == (self.facts.length, self.facts.written)
    }

    fn check(&self, now: &Facts) -> io::Result<()> {
        if self.is_as(now) {
            Ok(())
        } else {
            Err(io::Error::other("somebody wrote into the file"))
        }
    }
}

struct Compression {
    offer: Offer,
    load: Arc<Load>,
    limit: usize,
    copies: Arc<Copies>,
    site: Box<str>,
}

/// What the disk found.
struct Found {
    head: Head,
    content: Content,
}

enum Content {
    Copy(Bytes),
    File {
        first: Bytes,
        rest: Option<Source>,
        compress: Option<Encoding>,
    },
}

fn look(
    folder: &Arc<Folder>,
    wanted: &Wanted,
    question: &Question,
    part: usize,
    place: Taken,
    compression: Option<&Compression>,
    builds: Option<&Builds>,
) -> io::Result<Option<Found>> {
    let Some(parent) = folder.parent(wanted)? else {
        return Ok(None);
    };
    let Some((file, facts)) = parent.original()? else {
        return Ok(None);
    };
    let mut source = Source {
        file,
        facts,
        _place: place,
    };
    if let Some(builds) = builds {
        if let Some(bytes) = builds.read(folder, wanted, &mut source)? {
            return Ok(Some(Found {
                head: answer::describe(wanted, question, &source.facts),
                content: Content::Copy(bytes),
            }));
        }
    }
    let offer = compression.map(|c| &c.offer);
    let sibling = |file, weights| {
        let c = compression.filter(|_| !wanted.in_storage)?;
        let place = c
            .load
            .files
            .take(c.limit.saturating_sub(c.load.applications()))?;
        let (coding, file, facts) = c.copies.sibling(folder, wanted, &parent, file, weights)?;
        Some((
            coding,
            Source {
                file,
                facts,
                _place: place,
            },
        ))
    };
    let find = |file, encoding| {
        let c = compression?;
        c.copies.find(&c.site, folder, wanted, file, encoding)
    };
    begin(source, wanted, question, part, offer, sibling, find).map(Some)
}

/// A change before the head leaves lets us start again on the same open file.
fn begin(
    mut source: Source,
    wanted: &Wanted,
    question: &Question,
    part: usize,
    offer: Option<&Offer>,
    sibling: impl FnOnce(Facts, Weights) -> Option<(Sibling, Source)>,
    find: impl FnOnce(Facts, Encoding) -> Option<CopyOf>,
) -> io::Result<Found> {
    // A failed recheck goes straight to the usual bounded reads, even if another
    // copy has appeared in the meantime.
    let mut lookup = Some((sibling, find));
    let mut tries = 1;
    loop {
        let mut head = answer::describe(wanted, question, &source.facts);
        let weights = offer.and_then(|offer| offer.prepare_file(&mut head));
        let mut compress = weights.and_then(Weights::preferred);
        if let (Some(weights), Some((sibling, find))) = (weights, lookup.take()) {
            let disk = sibling(source.facts, weights).and_then(|(coding, other)| {
                let (content, length) = other.first_part(part)?;
                Some((coding, content, length))
            });
            let ready = disk.or_else(|| {
                let encoding = compress?;
                match find(source.facts, encoding)? {
                    CopyOf::Encoded(bytes) => {
                        let size = length(&bytes);
                        Some((Sibling::Encoded(encoding), Content::Copy(bytes), size))
                    }
                    CopyOf::Plain => {
                        compress = None;
                        None
                    }
                }
            });
            if let Some((coding, content, length)) = ready {
                // Both sources must still describe the same version of the original.
                let now = facts(&source.file.metadata()?);
                if now != source.facts {
                    source.facts = now;
                    continue;
                }
                coding.apply(&mut head.headers, length);
                head.bytes = 0..length;
                return Ok(Found { head, content });
            }
        }
        let length = head.bytes.end - head.bytes.start;
        let size = usize::try_from(length).unwrap_or(usize::MAX).min(part);
        let is_all = u64::try_from(size).unwrap_or(u64::MAX) == length;
        let first = source.read(head.bytes.start, size);
        let now = facts(&source.file.metadata()?);
        if source.is_as(&now) || tries == MOST_TRIES {
            source.check(&now)?;
            return Ok(Found {
                head,
                content: Content::File {
                    first: first?,
                    rest: (!is_all).then_some(source),
                    compress,
                },
            });
        }
        source.facts = now;
        tries += 1;
    }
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
        let compression = if site.response.compress {
            Offer::file(request, wanted.in_storage).map(|offer| Compression {
                load: Arc::clone(&self.load),
                limit: amount(self.view.current().server().connections()),
                offer,
                copies: Arc::clone(&self.copies),
                site: site.id().into(),
            })
        } else {
            None
        };
        let part = if many { FIRST_PART } else { ANSWER_BUFFER };
        let builds = question
            .whole_build(&wanted, &site.response.immutable)
            .then(|| Arc::clone(&self.builds));
        #[cfg(test)]
        let wait = slow::NEXT.take();
        let lookup = Arc::new(move |place| {
            #[cfg(test)]
            if let Some(wait) = &wait {
                wait();
            }
            look(
                &folder,
                &wanted,
                &question,
                part,
                place,
                compression.as_ref(),
                builds.as_deref(),
            )
        });
        let take = || self.load.files.take(usize::MAX);
        // It counts before Pitu looks whether there is room, or many at once would not see
        // each other.
        let mut first = take();
        let open = || {
            let place = first.take().or_else(take);
            let lookup = Arc::clone(&lookup);
            async move {
                let place = place.ok_or(io::Error::other("too many open files"))?;
                self.disk.begin(move || lookup(place))?.await?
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
        Some(self.file_response(found, site, part))
    }

    fn file_response(
        self: &Arc<Self>,
        Found { head, content }: Found,
        site: &Site,
        part: usize,
    ) -> Response<Answer> {
        if head.status.is_client_error() {
            let mut response = status(head.status);
            response.headers_mut().extend(head.headers);
            return response;
        }
        let (body, compress) = match content {
            Content::Copy(bytes) => (Answer::compressed_copy(bytes), None),
            Content::File {
                first,
                rest,
                compress,
            } => {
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
                (body, compress)
            }
        };
        let mut response = Response::new(body);
        *response.status_mut() = head.status;
        *response.headers_mut() = head.headers;
        if let Some(encoding) = compress {
            self.encode(&mut response, encoding);
        }
        response
    }

    /// The files that are open for visitors and the connections to applications share the
    /// room that the configuration leaves.
    pub(super) fn is_full(&self) -> bool {
        let open = self.load.applications() + self.load.files.count();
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
                source.check(&facts(&source.file.metadata()?))?;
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

#[cfg(test)]
mod slow;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::SystemTime;

    use http::{HeaderMap, HeaderValue, Method, StatusCode, header};

    use super::*;
    use crate::files::path::find;
    use crate::load::Gauge;

    #[tokio::test]
    async fn a_download_takes_its_turn_among_missing_style_sheets() {
        use std::task::Waker;

        use http_body_util::BodyExt;

        use crate::server::gateway::tests::gateway_at;

        let path = std::env::temp_dir().join(format!("pitu-turns-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let file = path.join("large.css");
        fs::write(&file, vec![7; 4 * ANSWER_BUFFER]).unwrap();
        let config = path.join("pitu.toml");
        let text = "[[sites]]\nhost='example.com'\nport=8001\n";
        fs::write(&config, format!("{text}public='{}'", path.display())).unwrap();
        let gateway = Arc::new(gateway_at("", 8001).0);
        gateway.view.live().reload(&config).unwrap();
        let revision = gateway.view.current();
        let site = &revision.config().sites[0];
        let request = http::Request::get("/large.css")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let mut body = gateway
            .file(&revision, site, &request, false, true)
            .await
            .unwrap()
            .into_body();
        let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(first.len(), FIRST_PART);

        // Hold the only worker until all the misses and the next read are waiting.
        let open = crate::disk::tests::hold_thread(&gateway.disk);
        let folders = revision.folders().of(site).unwrap();
        let mut misses = Vec::new();
        for i in 0..1_024 {
            let wanted = find(&format!("/{i}.css"), false).unwrap();
            let folder = Arc::clone(folders.holding(&wanted).unwrap());
            misses.push(
                gateway
                    .disk
                    .begin(move || {
                        assert!(folder.file(&wanted).unwrap().is_none());
                        // On this worker only the download reads bytes.
                        READS.get() == 1
                    })
                    .unwrap(),
            );
        }
        let mut cx = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        // The new revision has no public folder. The queued read keeps its file and turn.
        fs::write(&config, text).unwrap();
        gateway.view.live().reload(&config).unwrap();
        open.send(()).unwrap();
        let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(second.len(), FIRST_PART);
        let mut ahead = 0;
        for miss in misses {
            ahead += usize::from(miss.await.unwrap());
        }
        let rest = body.collect().await.unwrap().to_bytes();
        assert_eq!(rest, vec![7; 4 * ANSWER_BUFFER - 2 * FIRST_PART]);
        fs::remove_file(config).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(path).unwrap();
        assert_eq!(ahead, 1);
    }

    #[test]
    fn a_change_during_lookup_discards_the_copy_and_its_headers() {
        let path = std::env::temp_dir().join(format!("pitu-copy-{}.css", std::process::id()));
        let wanted = find("/over.css", false).unwrap();
        let parts = http::Request::get("/over.css")
            .header(header::ACCEPT_ENCODING, "gzip")
            .body(())
            .unwrap()
            .into_parts()
            .0;
        let question = Question::new(&parts.method, &parts.headers);
        let offer = Offer::file(&parts, false).unwrap();
        for new_length in [0, 511, 512, 1024] {
            fs::write(&path, [0; 1024]).unwrap();
            let file = File::open(&path).unwrap();
            let mut before = facts(&file.metadata().unwrap());
            if new_length == 1024 {
                // Only ctime differs, even on a disk whose clock has not ticked.
                before.changed.0 -= 1;
            }
            let source = Source {
                file,
                facts: before,
                _place: Arc::new(Gauge::default()).take(1).unwrap(),
            };
            let lookup = |file, encoding| {
                assert_eq!(file, before);
                assert_eq!(encoding, Encoding::Gzip);
                if new_length != 1024 {
                    fs::write(&path, vec![1; new_length]).unwrap();
                }
                Some(CopyOf::Encoded(Bytes::from_static(b"old copy")))
            };
            let found = begin(
                source,
                &wanted,
                &question,
                1024,
                Some(&offer),
                |_, _| None,
                lookup,
            )
            .unwrap();
            let Content::File {
                first,
                rest,
                compress,
            } = found.content
            else {
                panic!("sent the old copy");
            };
            assert_eq!(first, fs::read(&path).unwrap());
            assert!(rest.is_none());
            let now = facts(&fs::metadata(&path).unwrap());
            let mut right = answer::describe(&wanted, &question, &now);
            assert_eq!(
                compress,
                offer.prepare_file(&mut right).and_then(Weights::preferred)
            );
            assert_eq!(found.head.headers, right.headers);
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_precompressed_copy_that_changes_before_its_first_part_is_not_sent() {
        let path = std::env::temp_dir().join(format!("pitu-first-{}.br", std::process::id()));
        for (new, is_sent) in [
            ("one copy", true),
            ("a longer copy", false),
            ("short", false),
        ] {
            fs::write(&path, "one copy").unwrap();
            let file = File::open(&path).unwrap();
            let source = Source {
                facts: facts(&file.metadata().unwrap()),
                file,
                _place: Arc::new(Gauge::default()).take(1).unwrap(),
            };
            if !is_sent {
                fs::write(&path, new).unwrap();
            }
            assert_eq!(source.first_part(1024).is_some(), is_sent, "{new}");
        }
        fs::remove_file(path).unwrap();
    }

    /// Somebody writes into the file after Pitu looked at it and before it reads.
    #[test]
    fn a_short_file_that_is_written_over_has_the_tag_of_its_new_content() {
        let path = std::env::temp_dir().join(format!("pitu-over-{}.css", std::process::id()));
        let wanted = find("/over.css", false).unwrap();
        for (range, old, new, code, expected) in [
            (None, "old text", "new text", 200, "new text"),
            (None, "old text", "new", 200, "new"),
            (None, "old", "new text", 200, "new text"),
            (Some("bytes=0-2"), "old text", "new text", 206, "new"),
            (Some("bytes=4-"), "old text", "new", 416, ""),
        ] {
            fs::write(&path, old).unwrap();
            let file = File::options().read(true).write(true).open(&path).unwrap();
            // Longer ago than the clock of any disk needs to tell the two apart.
            file.set_modified(SystemTime::now() - Duration::from_secs(60))
                .unwrap();
            let before = facts(&file.metadata().unwrap());
            fs::write(&path, new).unwrap();
            let source = Source {
                file,
                facts: before,
                _place: Arc::new(Gauge::default()).take(1).unwrap(),
            };
            let mut headers = HeaderMap::new();
            if let Some(range) = range {
                headers.insert(header::RANGE, HeaderValue::from_static(range));
            }
            let question = Question::new(&Method::GET, &headers);
            let found = begin(
                source,
                &wanted,
                &question,
                1024,
                None,
                |_, _| unreachable!(),
                |_, _| unreachable!(),
            )
            .unwrap();
            assert_eq!(found.head.status, StatusCode::from_u16(code).unwrap());
            let Content::File { first, rest, .. } = found.content else {
                panic!()
            };
            assert_eq!(first, expected);
            assert!(rest.is_none());
            let now = facts(&fs::metadata(&path).unwrap());
            let right = answer::describe(&wanted, &question, &now).headers;
            assert_eq!(found.head.headers, right, "{new}");
        }
        fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod build_tests;
