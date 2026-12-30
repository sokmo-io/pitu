//! Large bodies that wait on the disk until all of them is there. [RFC 0009] has the reasons.
//!
//! A file has a name only for the moment between two calls of the system, so nothing stays
//! behind, however Pitu ends. No name has anything of a visitor in it. All calls here wait for
//! the disk, so only the threads of [`Store::disk`] make them.
//!
//! [RFC 0009]: https://github.com/sokmo-io/pitu/blob/main/docs/rfcs/0009-php-fpm.md#uploads

use std::fmt::{self, Display};
use std::fs::{DirBuilder, File};
use std::io::{self, ErrorKind};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstatvfs, open, openat, statat, unlinkat};
use rustix::io::Errno;
use rustix::process::geteuid;
use tokio::time::timeout;

use crate::config::Config;
use crate::disk::Disk;
use crate::load::{Gauge, Held, Saved, Taken, Visitor};

/// Where large bodies wait unless `--uploads` names another folder.
pub const FOLDER: &str = "/var/lib/pitu/uploads";
/// So much of the disk stays free, whatever the visitors send.
const KEPT: u64 = 1 << 30;
/// Uploads have threads of their own, so that a disk that is slow or full for them holds up
/// nobody who loads a file.
const THREADS: usize = 4;
/// Every name begins with this. A number and a counter follow.
const NAME: &str = "body-";
/// A start and a reload wait this long for the folder.
const LONGEST_LOOK: Duration = Duration::from_secs(5);
/// So many names in a row may be taken already.
const MOST_TRIES: usize = 100;

/// How much bodies may take on the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Room {
    /// All of them together.
    all: usize,
    /// Those of one visitor.
    one: usize,
}

/// Divide the space of a disk with this much `free` space, of which the bodies already have
/// `used`. What they take does not make the room smaller for them.
fn room(free: u64, used: u64) -> Room {
    let space = free.saturating_add(used);
    let all = (space / 2).min(space.saturating_sub(KEPT));
    let all = usize::try_from(all).unwrap_or(usize::MAX);
    Room { all, one: all / 2 }
}

/// Why a body has no place on the disk.
#[derive(Debug)]
pub enum Fault {
    /// There is no space for the bodies of all visitors.
    Full,
    /// This visitor has other bodies there, and all of them would be more than one may have.
    OfVisitor,
    /// The disk or its folder cannot be used.
    Disk(io::Error),
}

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge => {
                Self::Full
            }
            _ => Self::Disk(error),
        }
    }
}

/// Why no large body can be taken, for the log.
#[derive(Debug)]
pub struct Problem {
    path: PathBuf,
    why: String,
}

impl Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { path, why } = self;
        let path = path.display();
        write!(
            f,
            "The folder for uploads {path} is not used: {why}. PHP sites answer larger bodies \
             with 503 until this is solved"
        )
    }
}

/// Open the folder at `path`, and make it if there is none. Nobody else may look into it.
fn open_folder(path: &Path) -> Result<OwnedFd, String> {
    let made = DirBuilder::new().recursive(true).mode(0o700).create(path);
    made.map_err(|error| error.to_string())?;
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let folder = open(path, flags, Mode::empty());
    let folder = File::from(folder.map_err(|error| io::Error::from(error).to_string())?);
    // Of the folder that is open now, whatever is at this path a moment later.
    let facts = folder.metadata().map_err(|error| error.to_string())?;
    if facts.uid() != geteuid().as_raw() {
        let owner = facts.uid();
        return Err(format!(
            "it belongs to user {owner} and not to the user of Pitu"
        ));
    }
    if facts.mode() & 0o077 != 0 {
        return Err("other users can use it. Set the mode to 0700".into());
    }
    Ok(folder.into())
}

/// The name of a file, from the number of the process and a counter.
fn name(process: u32, number: u64) -> String {
    format!("{NAME}{process}-{number}")
}

/// Whether [`name`] gives this one.
fn is_own(found: &[u8]) -> bool {
    let numbers = || {
        let numbers = std::str::from_utf8(found).ok()?.strip_prefix(NAME)?;
        let (process, number) = numbers.split_once('-')?;
        Some((process.parse().ok()?, number.parse().ok()?))
    };
    numbers().is_some_and(|(process, number)| name(process, number).as_bytes() == found)
}

/// Remove the files whose names a power cut brought back. Another Pitu can use the same
/// folder, and loses nothing: its files need no name.
fn clean(folder: &OwnedFd) -> rustix::io::Result<()> {
    for entry in Dir::read_from(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if !is_own(name.to_bytes()) {
            continue;
        }
        match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(facts) if FileType::from_raw_mode(facts.st_mode) == FileType::RegularFile => {
                unname(folder, name)?;
            }
            Ok(_) | Err(Errno::NOENT) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn unname(folder: &OwnedFd, name: impl rustix::path::Arg) -> rustix::io::Result<()> {
    match unlinkat(folder, name, AtFlags::empty()) {
        Err(Errno::NOENT) => Ok(()),
        unnamed => unnamed,
    }
}

/// The folder for large bodies, and what is in it.
#[derive(Debug)]
pub struct Store {
    path: PathBuf,
    /// Open since Pitu looked at its rights.
    folder: Mutex<Option<Arc<OwnedFd>>>,
    disk: Disk,
    /// The number in the next name.
    next: AtomicU64,
    /// The bytes of all bodies.
    used: Arc<Gauge>,
    /// What a test says about the space of the disk, or the highest number.
    space: AtomicU64,
}

impl Store {
    /// Use the folder at `path`. Nothing happens there before the first body or a call of
    /// [`prepare`](Self::prepare).
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            folder: Mutex::new(None),
            disk: Disk::new(THREADS),
            next: AtomicU64::new(0),
            used: Arc::default(),
            space: AtomicU64::new(u64::MAX),
        }
    }

    /// Make the folder if there is none, look at its rights, and remove what a power cut left.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder cannot be used. The next body tries it again.
    pub fn prepare(&self) -> Result<(), Problem> {
        let problem = |why| Problem {
            path: self.path.clone(),
            why,
        };
        *self.folder() = None;
        let folder = open_folder(&self.path).map_err(problem)?;
        clean(&folder).map_err(|error| problem(io::Error::from(error).to_string()))?;
        *self.folder() = Some(Arc::new(folder));
        Ok(())
    }

    /// The same if a site of `config` needs it, on one of the threads for this disk. If the
    /// disk hangs, the thread goes on, and the other sites do not wait for it.
    ///
    /// # Errors
    ///
    /// The same, or that it takes too long.
    pub async fn prepare_for(self: &Arc<Self>, config: &Config) -> Result<(), Problem> {
        if config.sites.iter().all(|site| site.php.is_none()) {
            return Ok(());
        }
        let store = Arc::clone(self);
        let prepare = async { self.disk.begin(move || store.prepare())?.await };
        let why = match timeout(LONGEST_LOOK, prepare).await {
            Ok(Ok(prepared)) => return prepared,
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the disk does not answer".into(),
        };
        let path = self.path.clone();
        Err(Problem { path, why })
    }

    /// The threads that wait for this disk.
    pub fn disk(&self) -> &Disk {
        &self.disk
    }

    /// The number of bytes that wait now.
    pub fn used(&self) -> usize {
        self.used.count()
    }

    /// Act as if the disk had this much space for the bodies and for what stays free, so that a
    /// test needs no full disk.
    #[doc(hidden)]
    pub fn pretend_space(&self, bytes: u64) {
        self.space.store(bytes, Ordering::Relaxed);
    }

    fn folder(&self) -> MutexGuard<'_, Option<Arc<OwnedFd>>> {
        self.folder.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn opened(&self) -> io::Result<Arc<OwnedFd>> {
        let folder = self.folder().clone();
        folder.map_or_else(
            || {
                let folder = open_folder(&self.path).map_err(io::Error::other)?;
                let folder = Arc::new(folder);
                *self.folder() = Some(Arc::clone(&folder));
                Ok(folder)
            },
            Ok,
        )
    }

    /// Make an empty file without a name.
    fn file(&self) -> io::Result<File> {
        let folder = self.opened()?;
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let process = std::process::id();
        for _ in 0..MOST_TRIES {
            let number = self.next.fetch_add(1, Ordering::Relaxed);
            let name = name(process, number);
            match openat(&folder, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
                Ok(file) => {
                    // One that keeps its name would stay behind.
                    unname(&folder, name.as_str())?;
                    return Ok(file.into());
                }
                Err(Errno::EXIST) => {}
                Err(error) => {
                    // Somebody removed the folder, so the next body makes a new one.
                    if error == Errno::NOENT {
                        *self.folder() = None;
                    }
                    return Err(error.into());
                }
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    /// Make a file for one body. `place` counts it among the open files.
    ///
    /// # Errors
    ///
    /// Returns an error if the system makes no file.
    pub fn begin(
        self: &Arc<Self>,
        visitor: Option<&Arc<Visitor>>,
        place: Taken,
    ) -> io::Result<Stored> {
        let file = match self.file() {
            Err(error) if error.kind() == ErrorKind::NotFound => self.file(),
            file => file,
        }?;
        Ok(Stored {
            open: Some(Open {
                file,
                all: self.used.hold(0),
                visitor: visitor.map(Visitor::save),
                _place: place,
            }),
            length: 0,
            uploads: Arc::clone(self),
        })
    }

    fn room(&self, file: &File) -> io::Result<Room> {
        let used = u64::try_from(self.used()).unwrap_or(u64::MAX);
        let free = match self.space.load(Ordering::Relaxed) {
            u64::MAX => {
                let facts = fstatvfs(file)?;
                // Without what only root may use.
                facts.f_bavail.saturating_mul(facts.f_frsize)
            }
            space => space.saturating_sub(used),
        };
        Ok(room(free, used))
    }
}

/// An open file and what it counts for. The file is the first to go.
#[derive(Debug)]
struct Open {
    file: File,
    all: Held,
    visitor: Option<Saved>,
    _place: Taken,
}

impl Open {
    /// Count this many bytes more, if there is room for them.
    fn grow(&mut self, bytes: usize, room: Room) -> Result<(), Fault> {
        // The visitor first, so that one who is refused never takes room from the others.
        if let Some(visitor) = &mut self.visitor {
            if !visitor.try_grow(bytes, room.one) {
                return Err(too_much(visitor));
            }
        }
        if self.all.try_grow(bytes, room.all) {
            return Ok(());
        }
        if let Some(visitor) = &mut self.visitor {
            visitor.give_back(bytes);
        }
        Err(Fault::Full)
    }
}

/// Why a visitor has no room for more. With a single body, the disk is too small and nobody
/// took too much.
fn too_much(visitor: &Saved) -> Fault {
    if visitor.is_only() {
        Fault::Full
    } else {
        Fault::OfVisitor
    }
}

/// A body on the disk. The space is free again soon after this is dropped, wherever that is.
#[derive(Debug)]
pub struct Stored {
    /// There until the drop.
    open: Option<Open>,
    length: u64,
    uploads: Arc<Store>,
}

impl Stored {
    fn open(&self) -> io::Result<&Open> {
        self.open.as_ref().ok_or(ErrorKind::NotFound.into())
    }

    /// Whether this many bytes more would have room now. They do not count yet, or whoever only
    /// announces much would take the room of the others.
    ///
    /// # Errors
    ///
    /// Returns an error if they have none.
    pub fn expect(&self, bytes: u64) -> Result<(), Fault> {
        let room = self.uploads.room(&self.open()?.file)?;
        let bytes = usize::try_from(bytes).map_err(|_| Fault::Full)?;
        let fits = |used: usize, room| used.checked_add(bytes).is_some_and(|sum| sum <= room);
        match &self.open()?.visitor {
            Some(visitor) if !fits(visitor.of_visitor(), room.one) => Err(too_much(visitor)),
            _ if !fits(self.uploads.used(), room.all) => Err(Fault::Full),
            _ => Ok(()),
        }
    }

    /// Write the next part.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no room for it, or if the disk does not take it.
    pub fn add(&mut self, bytes: &[u8]) -> Result<(), Fault> {
        let room = self.uploads.room(&self.open()?.file)?;
        if let Some(open) = &mut self.open {
            open.grow(bytes.len(), room)?;
            open.file.write_all_at(bytes, self.length)?;
            self.length += bytes.len() as u64;
        }
        Ok(())
    }

    /// Read exactly these bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if the disk does not give them back.
    pub fn read(&self, at: u64, size: usize) -> io::Result<Vec<u8>> {
        let mut bytes = vec![0; size];
        self.open()?.file.read_exact_at(&mut bytes, at)?;
        Ok(bytes)
    }

    /// The threads for this file.
    pub fn disk(&self) -> &Disk {
        &self.uploads.disk
    }

    /// How much was written.
    pub fn length(&self) -> u64 {
        self.length
    }
}

impl Drop for Stored {
    /// Giving back a large file takes the disk a while, so no thread of a connection does it.
    fn drop(&mut self) {
        let open = self.open.take();
        if let Ok(work) = self.uploads.disk.go_on(move || drop(open)) {
            work.leave();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::mpsc::channel;
    use std::time::Instant;

    use super::*;
    use crate::load::Visitors;

    const GIB: u64 = 1 << 30;

    /// A path where nothing is.
    fn place(name: &str) -> PathBuf {
        let id = std::process::id();
        let path = std::env::temp_dir().join(format!("pitu-uploads-{id}-{name}"));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn taken() -> Taken {
        Arc::new(Gauge::default()).take(1).unwrap()
    }

    fn settles(uploads: &Store) {
        let start = Instant::now();
        while uploads.used() > 0 {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "never given back"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn some_of_the_disk_always_stays_free() {
        for (free, used, all) in [
            (0, 0, 0),
            (GIB, 0, 0),
            (GIB + 10, 0, 10),
            // Below two of what stays free, that is the limit, and above it the half.
            (2 * GIB, 0, GIB),
            (40 * GIB, 0, 20 * GIB),
            // What is there already takes nothing from the room of all.
            (30 * GIB, 10 * GIB, 20 * GIB),
            // Something else filled the disk in the meantime.
            (0, 3 * GIB, 3 * GIB / 2),
            (GIB / 2, GIB, GIB / 2),
        ] {
            let room = room(free, used);
            assert_eq!(room.all as u64, all, "{free} {used}");
            assert_eq!(room.one, room.all / 2);
        }
        // No number of a broken file system makes it panic.
        let _ = room(u64::MAX, u64::MAX);
    }

    #[test]
    fn the_folder_and_its_files_are_for_pitu_alone() {
        let path = place("rights").join("below");
        let uploads = Arc::new(Store::new(path.clone()));
        uploads.prepare().unwrap();
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        let mut stored = uploads.begin(None, taken()).unwrap();
        stored.add(b"secret").unwrap();
        let facts = stored.open().unwrap().file.metadata().unwrap();
        assert_eq!((facts.mode() & 0o777, facts.nlink()), (0o600, 0));
        // Nobody finds it, and a kill leaves nothing.
        assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
        assert_eq!(stored.read(2, 3).unwrap(), b"cre");
        assert!(stored.read(4, 3).is_err());
        drop(stored);
        settles(&uploads);
        for mode in [0o701, 0o710, 0o750, 0o755, 0o777, 0o1777] {
            fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
            let problem = uploads.prepare().unwrap_err().to_string();
            assert!(problem.contains("Set the mode to 0700"), "{problem}");
            assert!(uploads.begin(None, taken()).is_err(), "{mode:o}");
        }
        // It needs no new start.
        fs::set_permissions(&path, Permissions::from_mode(0o700)).unwrap();
        uploads.begin(None, taken()).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
        // Somebody removed the folder.
        uploads.begin(None, taken()).unwrap();
        // A file is in its place.
        fs::remove_dir_all(&path).unwrap();
        fs::write(&path, "").unwrap();
        assert!(uploads.prepare().is_err());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Neither a start nor a reload may wait for it, because the other sites need no such disk.
    #[tokio::test(start_paused = true)]
    async fn a_disk_that_hangs_is_not_waited_for() {
        let path = place("hangs");
        let uploads = Arc::new(Store::new(path.clone()));
        let site = "[[sites]]\nhost = 'example.com'\n";
        let php = Config::parse(&format!(
            "{site}public = '/a'\nphp = {{ socket = '/run/a.sock' }}\n"
        ));
        let (php, other) = (php.unwrap(), Config::parse(&format!("{site}port = 1\n")));
        let gates: Vec<_> = (0..THREADS)
            .map(|_| {
                let (open, gate) = channel::<()>();
                let (started, busy) = channel();
                let held = uploads.disk().go_on(move || {
                    started.send(()).unwrap();
                    gate.recv()
                });
                busy.recv().unwrap();
                (open, held.unwrap())
            })
            .collect();
        let start = tokio::time::Instant::now();
        let problem = uploads.prepare_for(&php).await.unwrap_err().to_string();
        assert!(problem.contains("the disk does not answer"), "{problem}");
        assert_eq!(start.elapsed().as_secs(), LONGEST_LOOK.as_secs());
        // Without PHP, nobody asks.
        uploads.prepare_for(&other.unwrap()).await.unwrap();
        assert!(!path.exists());
        drop(gates);
        tokio::time::resume();
        uploads.prepare_for(&php).await.unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    /// Its owner could read every upload.
    #[test]
    fn a_folder_of_somebody_else_is_refused() {
        if geteuid().is_root() {
            return;
        }
        let problem = Store::new("/usr".into()).prepare().unwrap_err();
        let expected = "The folder for uploads /usr is not used: it belongs to user 0 and not to \
                        the user of Pitu. PHP sites answer larger bodies with 503 until this is \
                        solved";
        assert_eq!(problem.to_string(), expected);
    }

    #[test]
    fn only_what_a_power_cut_left_is_removed() {
        let path = place("left");
        let uploads = Arc::new(Store::new(path.clone()));
        uploads.prepare().unwrap();
        let others = [
            "body-",
            "body-1",
            "body-1-",
            "body--1",
            "body-1-2-3",
            "body-1-2.txt",
            "body-a-1",
            "Body-1-2",
            "notes",
            ".body-1-2",
            "body-1-\u{664}",
            // No number of a process or of a counter is written like this.
            "body-01-2",
            "body-1-002",
            "body-1-+2",
            "body-4294967296-1",
            "body-1-18446744073709551616",
        ];
        for name in others.iter().chain(&[
            "body-1-2",
            "body-4294967295-0",
            "body-1-18446744073709551615",
        ]) {
            fs::write(path.join(name), "x").unwrap();
        }
        fs::create_dir(path.join("body-7-7")).unwrap();
        symlink("notes", path.join("body-8-8")).unwrap();
        uploads.prepare().unwrap();
        let mut left: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        let mut expected: Vec<_> = others.iter().map(std::ffi::OsString::from).collect();
        expected.extend(["body-7-7".into(), "body-8-8".into()]);
        expected.sort();
        assert_eq!(left, expected);
        // A name that is taken is no obstacle.
        let process = std::process::id();
        fs::write(path.join(format!("{NAME}{process}-0")), "x").unwrap();
        uploads.begin(None, taken()).unwrap();
        fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn bodies_share_the_room_and_give_it_back() {
        let path = place("room");
        let uploads = Arc::new(Store::new(path.clone()));
        // Room for 400 bytes, and for 200 of one visitor.
        uploads.pretend_space(KEPT + 400);
        let visitors = Visitors::default();
        let [one, two, three] = [1, 2, 3].map(|n| visitors.at([10, 0, 0, n].into()));
        let begin = |visitor| uploads.begin(Some(visitor), taken()).unwrap();
        let (mut first, mut second) = (begin(&one), begin(&one));
        first.add(&[1; 150]).unwrap();
        assert!(matches!(first.add(&[1; 51]), Err(Fault::Full)));
        assert!(matches!(second.add(&[1; 51]), Err(Fault::OfVisitor)));
        assert!(matches!(second.expect(51), Err(Fault::OfVisitor)));
        second.expect(50).unwrap();
        second.add(&[1; 50]).unwrap();
        // What was refused does not count, and neither does what was only announced.
        assert_eq!((uploads.used(), second.length()), (200, 50));
        let (mut third, mut fourth) = (begin(&two), begin(&three));
        third.add(&[1; 200]).unwrap();
        assert!(matches!(fourth.add(&[1]), Err(Fault::Full)));
        assert!(matches!(fourth.expect(u64::MAX), Err(Fault::Full)));
        drop((first, second));
        while uploads.used() > 200 {
            std::thread::yield_now();
        }
        fourth.add(&[1; 200]).unwrap();
        drop((third, fourth));
        settles(&uploads);
        drop((one, two, three));
        assert_eq!(visitors.count(), 0);
        fs::remove_dir_all(path).unwrap();
    }

    /// Whatever visitors send and in whatever order: nobody has more than their part, a refusal
    /// counts for nothing, and the disk has what was counted.
    #[test]
    fn no_order_of_bodies_takes_more_than_the_room() {
        let path = place("any-order");
        let uploads = Arc::new(Store::new(path.clone()));
        let room = Room {
            all: 4000,
            one: 2000,
        };
        uploads.pretend_space(KEPT + 4000);
        let visitors = Visitors::default();
        let visitors = [1, 2, 3, 4].map(|n| visitors.at([10, 0, 0, n].into()));
        let mut bodies: Vec<(usize, Stored)> = Vec::new();
        // Marsaglia's xorshift64. A failure repeats on every machine.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % below as u64).unwrap()
        };
        let (mut taken_in, mut refused) = (0, 0);
        for _ in 0..5000 {
            let step = random(10);
            if bodies.is_empty() || (step < 2 && bodies.len() < 20) {
                let who = random(visitors.len());
                bodies.push((who, uploads.begin(Some(&visitors[who]), taken()).unwrap()));
            } else if step == 2 {
                let expected = uploads.used();
                let (_, body) = bodies.swap_remove(random(bodies.len()));
                let expected = expected - usize::try_from(body.length()).unwrap();
                drop(body);
                while uploads.used() > expected {
                    std::thread::yield_now();
                }
            } else {
                let at = random(bodies.len());
                let size = random(700);
                let (before, length) = (uploads.used(), bodies[at].1.length());
                let whose = bodies[at].0;
                let own = bodies.iter().filter(|(who, _)| *who == whose);
                let own: u64 = own.map(|(_, body)| body.length()).sum();
                let fits = bodies[at].1.expect(size as u64).is_ok();
                // Nobody is refused who has room.
                let has_room = own + size as u64 <= room.one as u64;
                assert_eq!(fits, has_room && before + size <= room.all);
                assert_eq!(uploads.used(), before);
                // A look says the same as the write after it, when nobody comes between.
                assert_eq!(bodies[at].1.add(&vec![1; size]).is_ok(), fits);
                let grown = if fits { size } else { 0 };
                assert_eq!(uploads.used(), before + grown);
                assert_eq!(bodies[at].1.length(), length + grown as u64);
                (taken_in, refused) = (taken_in + usize::from(fits), refused + usize::from(!fits));
            }
            let of = |who| {
                let own = bodies.iter().filter(|(whose, _)| *whose == who);
                own.map(|(_, body)| body.length()).sum::<u64>()
            };
            let each = [0, 1, 2, 3].map(of);
            assert_eq!(each.iter().sum::<u64>(), uploads.used() as u64);
            assert!(uploads.used() <= room.all);
            assert!(
                each.iter().all(|&bytes| bytes <= room.one as u64),
                "{each:?}"
            );
        }
        assert!(taken_in > 500 && refused > 500, "{taken_in} {refused}");
        drop(bodies);
        settles(&uploads);
        fs::remove_dir_all(path).unwrap();
    }
}
