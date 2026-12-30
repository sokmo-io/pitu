//! The folders of the sites, and files in them.
//!
//! A folder is opened with the configuration and stays the same until the next reload, also
//! when a deploy moves the link that led to it. Every file is opened from there, one name
//! after the other and without following a link. So nothing that a site writes into its
//! folder leads out of it, not even while Pitu looks.
//!
//! Everything here can wait for the disk.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsStr;
use std::fmt::{self, Display, Formatter};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};
use rustix::io::Errno;
use rustix::process::geteuid;

use super::answer::Facts;
use super::path::Wanted;
use crate::config::{Config, Php, Site};
use crate::load::Gauge;
use crate::turns::Turns;

/// The administrator of the system.
const ROOT: u32 = 0;
/// So many links Linux follows in one path.
const MOST_LINKS: usize = 40;
/// How often to look for all folders while a deploy moves them.
const TRIES: usize = 3;
/// These lie in the folder of an application, next to its public one.
const OF_APPLICATIONS: [&str; 2] = ["artisan", ".env"];

/// The program of a site that PHP-FPM runs.
const PROGRAM: &str = "index.php";

/// To look inside a folder, nobody has to be allowed to list it.
#[cfg(target_os = "linux")]
const FOLDER: OFlags = OFlags::PATH;
#[cfg(not(target_os = "linux"))]
const FOLDER: OFlags = OFlags::RDONLY;

#[cfg(test)]
thread_local! {
    pub(crate) static OPENS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Open a folder below another one, unless it is a link.
fn step(folder: impl AsFd, name: &[u8]) -> rustix::io::Result<OwnedFd> {
    let flags = FOLDER | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    #[cfg(test)]
    OPENS.set(OPENS.get() + 1);
    openat(folder, name, flags, Mode::empty())
}

/// One open folder.
#[derive(Debug)]
pub struct Folder {
    handle: File,
    /// Includes compressed copies that only a slow visitor still holds.
    pub(crate) compressed: Arc<crate::load::Gauge>,
    /// The device and the number of the folder on it.
    id: (u64, u64),
    /// Its path without any link.
    pub(crate) real: Arc<Path>,
}

impl Folder {
    /// Open the folder at `path`, which the configuration names. Links on the way are
    /// followed, but see [`Fault::OtherOwner`].
    fn open(path: &Path) -> Result<Self, Fault> {
        let way = Way::to(path, geteuid().as_raw())?;
        // The way has no link any more, so one that is there now was put in place meanwhile.
        let mut handle = File::open("/")?;
        for name in way.names() {
            handle = step(&handle, name.as_bytes())?.into();
        }
        let facts = handle.metadata()?;
        way.check(facts.uid())?;
        for name in OF_APPLICATIONS {
            match statat(&handle, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(_) => return Err(Fault::Application(name)),
                Err(Errno::NOENT) => {}
                // Linux opens a folder also without the right to look for a file in it.
                Err(error) => return Err(error.into()),
            }
        }
        Ok(Self {
            handle,
            compressed: Arc::default(),
            id: (facts.dev(), facts.ino()),
            real: way.real.into(),
        })
    }

    /// Its path when it was opened, without any link. So it names one release.
    pub fn real(&self) -> &Path {
        &self.real
    }

    /// Whether PHP has something to run here.
    fn check_program(&self) -> Result<(), Fault> {
        match statat(&self.handle, PROGRAM, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(facts) if FileType::from_raw_mode(facts.st_mode) == FileType::RegularFile => Ok(()),
            Ok(_) | Err(Errno::NOENT) => Err(Fault::NoProgram),
            Err(error) => Err(error.into()),
        }
    }

    /// Whether PHP still finds the program at the path that it gets.
    fn has_program_at_path(&self) -> bool {
        let is_same = |facts: fs::Metadata| (facts.dev(), facts.ino()) == self.id;
        fs::symlink_metadata(&self.real).is_ok_and(is_same) && self.check_program().is_ok()
    }

    /// Open a file in this folder. There is none if one of the names is missing, is a link or
    /// is not what it has to be.
    ///
    /// # Errors
    ///
    /// Returns an error if there is something, and the system does not let Pitu read it.
    pub fn file(&self, wanted: &Wanted) -> io::Result<Option<(File, Facts)>> {
        let Some(parent) = self.parent(wanted)? else {
            return Ok(None);
        };
        parent.original()
    }

    pub(crate) fn parent<'a>(&'a self, wanted: &'a Wanted) -> io::Result<Option<Parent<'a>>> {
        optional(self.find(wanted))
    }

    fn find<'a>(&'a self, wanted: &'a Wanted) -> rustix::io::Result<Parent<'a>> {
        let mut names = wanted.names().peekable();
        let mut last: Option<OwnedFd> = None;
        while let Some(name) = names.next() {
            if names.peek().is_none() {
                return Ok(Parent {
                    root: &self.handle,
                    last,
                    name,
                });
            }
            let from = last.as_ref().map_or(self.handle.as_fd(), AsFd::as_fd);
            last = Some(step(from, name)?);
        }
        Err(Errno::NOENT)
    }
}

/// Both names must start at the same open directory, even across a rename.
pub(crate) struct Parent<'a> {
    root: &'a File,
    last: Option<OwnedFd>,
    name: &'a [u8],
}

impl Parent<'_> {
    pub(crate) fn original(&self) -> io::Result<Option<(File, Facts)>> {
        self.open(self.name)
    }

    pub(crate) fn sibling(
        &self,
        coding: crate::compression::Sibling,
    ) -> io::Result<Option<(File, Facts)>> {
        self.open(&[self.name, coding.suffix()].concat())
    }

    fn open(&self, name: &[u8]) -> io::Result<Option<(File, Facts)>> {
        let from = self.last.as_ref().map_or(self.root.as_fd(), AsFd::as_fd);
        // Without waiting for whoever writes to a pipe. A plain file does not mind.
        let flags =
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
        #[cfg(test)]
        OPENS.set(OPENS.get() + 1);
        let Some(fd) = optional(openat(from, name, flags, Mode::empty()))? else {
            return Ok(None);
        };
        // What was opened counts, because another file can take the name at any time.
        let file = File::from(fd);
        let metadata = file.metadata()?;
        Ok(metadata.is_file().then(|| (file, facts(&metadata))))
    }
}

fn optional<T>(result: rustix::io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(
            Errno::NOENT
            | Errno::NOTDIR
            | Errno::LOOP
            // A socket.
            | Errno::NXIO
            | Errno::OPNOTSUPP
            // Names that this disk cannot have.
            | Errno::NAMETOOLONG
            | Errno::INVAL
            | Errno::ILSEQ,
        ) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// What the system says about a file.
pub(crate) fn facts(metadata: &fs::Metadata) -> Facts {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let now = now.unwrap_or_default().as_secs();
    let modified = u64::try_from(metadata.mtime()).ok();
    Facts {
        length: metadata.len(),
        modified: modified.filter(|&second| second <= now),
        written: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
        id: (metadata.dev(), metadata.ino()),
    }
}

/// Follow every link on the way to `path`, and return where it leads. `look` gets each place on
/// the way, and whether that is the last name of it. Without facts from `look`, it ends there.
fn follow(
    path: &Path,
    mut look: impl FnMut(&Path, bool) -> Result<Option<fs::Metadata>, Fault>,
) -> Result<PathBuf, Fault> {
    let mut real = PathBuf::from("/");
    let mut links = 0;
    let names = |path: &Path| -> VecDeque<_> {
        let names = path.components().filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some("..".into()),
            _ => None,
        });
        names.collect()
    };
    let mut left = names(path);
    while let Some(name) = left.pop_front() {
        if name == ".." {
            real.pop();
            continue;
        }
        real.push(&name);
        let Some(facts) = look(&real, left.is_empty())? else {
            break;
        };
        if !facts.is_symlink() {
            continue;
        }
        links += 1;
        if links > MOST_LINKS {
            return Err(Fault::Unreadable(Errno::LOOP.into()));
        }
        let target = fs::read_link(&real)?;
        if target.is_absolute() {
            real = PathBuf::from("/");
        } else {
            real.pop();
        }
        let mut next = names(&target);
        next.append(&mut left);
        left = next;
    }
    Ok(real)
}

/// The way to a folder, after every link on it was followed.
#[derive(Debug, PartialEq, Eq)]
struct Way {
    real: PathBuf,
    /// The first place on the way that belongs neither to the administrator nor to Pitu, and
    /// its owner. From there on, that user decides where the way goes.
    owner: Option<(PathBuf, u32)>,
}

impl Way {
    fn to(path: &Path, own: u32) -> Result<Self, Fault> {
        let mut owner = None;
        let real = follow(path, |place, _| {
            let facts = fs::symlink_metadata(place)?;
            let of = facts.uid();
            if owner.is_none() && of != ROOT && of != own {
                owner = Some((place.to_owned(), of));
            }
            Ok(Some(facts))
        })?;
        Ok(Self { real, owner })
    }

    fn names(&self) -> impl Iterator<Item = &OsStr> {
        self.real.components().filter_map(|part| match part {
            Component::Normal(name) => Some(name),
            _ => None,
        })
    }

    /// Whether the folder at the end of the way, which belongs to `last`, is one that the
    /// user who decides about the way has anyway.
    fn check(&self, last: u32) -> Result<(), Fault> {
        match &self.owner {
            Some((place, owner)) if *owner != last => Err(Fault::OtherOwner {
                real: self.real.clone(),
                last,
                place: place.clone(),
                owner: *owner,
            }),
            _ => Ok(()),
        }
    }
}

/// Why a folder or a socket cannot be used.
#[derive(Debug)]
enum Fault {
    Unreadable(io::Error),
    /// A user decides where the way goes, and it goes to a folder of somebody else. Pitu can
    /// read more than that user, such as the keys of all sites, so this would give it away.
    OtherOwner {
        real: PathBuf,
        last: u32,
        place: PathBuf,
        owner: u32,
    },
    /// It has this file in it, so it is a whole application.
    Application(&'static str),
    /// PHP-FPM serves the site, and there is no `index.php`, or it is a link.
    NoProgram,
    /// This user has a place on the way to a socket, and could lead it to another site.
    Owned(PathBuf, u32),
    /// Not only its owner may write in this folder on the way to a socket.
    Writable(PathBuf),
    /// There is no such folder on the way to a socket.
    Missing(PathBuf),
    /// Where a socket really is, and the system cannot take that.
    TooLong(PathBuf),
    /// Something else is where the socket has to be.
    NotSocket(PathBuf),
    /// The way to a socket changed while Pitu opened the folder of its program.
    Moved,
    /// This site comes before, and has another number of processes for the same socket.
    OtherNumber(String),
}

/// What has to be true for each place on the way to a socket.
const RULE: &str = "Each folder and link on the way to a socket has to belong to root or to the \
                    user of Pitu, and nobody else may write there";

impl From<io::Error> for Fault {
    fn from(error: io::Error) -> Self {
        Self::Unreadable(error)
    }
}

impl From<Errno> for Fault {
    fn from(error: Errno) -> Self {
        Self::Unreadable(error.into())
    }
}

/// What a site does without the folder that the configuration names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Instead {
    LastFolder,
    LastRelease(u16),
    /// PHP-FPM runs the last program, at the socket that belongs to it.
    LastProgram,
    /// There is no program that PHP-FPM could run.
    OnlyFiles,
    Nothing,
    Application,
    /// So many processes count for all sites at the socket.
    Processes(u32),
}

impl Instead {
    fn for_public(
        site: &Site,
        before: Option<&OfSite>,
        socket: Option<&Path>,
        ports: &HashSet<u16>,
    ) -> Self {
        match (before, site.php.is_some()) {
            (Some(before), false) => match before.port {
                // A port given to another site or to a path cannot serve the old release any more.
                Some(port) if site.port != Some(port) && ports.contains(&port) => Self::Application,
                Some(port) => Self::LastRelease(port),
                // PHP-FPM ran the last release, and the new application cannot go with its files.
                None if site.port.is_some() => Self::Application,
                None => Self::LastFolder,
            },
            (Some(_), true) if socket.is_some() => Self::LastProgram,
            (Some(_), true) => Self::OnlyFiles,
            (None, true) => Self::Nothing,
            (None, false) => Self::Application,
        }
    }
}

/// Which path in a site needs attention.
#[derive(Debug, Clone, Copy)]
pub enum Part {
    /// The public folder.
    Public,
    /// The folder for uploads.
    Storage,
    /// The PHP socket.
    Socket,
}

/// A folder or a socket of a site that Pitu does not use as the configuration says.
#[derive(Debug)]
pub struct Problem {
    site: String,
    what: Part,
    path: PathBuf,
    fault: Fault,
    instead: Instead,
}

impl Problem {
    /// What failed for the checking user, when the service user may get another answer.
    pub fn access_problem(&self) -> Option<String> {
        match &self.fault {
            Fault::Unreadable(error) if error.kind() == ErrorKind::PermissionDenied => {
                Some(format!("Permission denied opening {}", quoted(&self.path)))
            }
            Fault::Owned(place, owner) => Some(format!(
                "Socket path {} belongs to UID {owner}",
                quoted(place)
            )),
            Fault::OtherOwner {
                real,
                last,
                place,
                owner,
            } => Some(format!(
                "{} belongs to UID {last} and {} to UID {owner}",
                quoted(real),
                quoted(place)
            )),
            _ => None,
        }
    }

    /// The site and the setting that led to this problem.
    pub fn setting(&self) -> (&str, Part) {
        (&self.site, self.what)
    }
}

/// A path as one line, whatever is in it. The user of a site can choose where a link points.
fn quoted(path: &Path) -> String {
    format!("{:?}", path.to_string_lossy())
}

impl Display for Problem {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Self {
            site, what, path, ..
        } = self;
        let what = match what {
            Part::Public => "public folder",
            Part::Storage => "storage folder",
            Part::Socket => "socket",
        };
        let path = quoted(path);
        if let Fault::OtherNumber(first) = &self.fault {
            write!(
                f,
                "Site {site}: processes is not the same as for site {first}, and {path} is the \
                 same socket"
            )?;
        } else {
            write!(f, "Site {site}: the {what} {path} is not used: ")?;
        }
        match &self.fault {
            Fault::Unreadable(error) => match error.kind() {
                ErrorKind::NotFound => f.write_str("it does not exist")?,
                ErrorKind::NotADirectory => f.write_str("it is not a folder")?,
                ErrorKind::PermissionDenied => {
                    f.write_str("the user of Pitu has no right to open it")?;
                }
                _ => write!(f, "{error}")?,
            },
            Fault::OtherOwner {
                real,
                last,
                place,
                owner,
            } => write!(
                f,
                "{} belongs to user {last}, but the way to it to user {owner}, who has {}. \
                 Give both the same owner",
                quoted(real),
                quoted(place)
            )?,
            Fault::Application(name) => write!(
                f,
                "it has {name} in it, so it is the whole application. Name its public folder"
            )?,
            Fault::NoProgram => write!(f, "it has no {PROGRAM}, or that is a link")?,
            Fault::Owned(place, owner) => {
                write!(f, "{} belongs to user {owner}. {RULE}", quoted(place))?;
            }
            Fault::Writable(place) => {
                let place = quoted(place);
                write!(f, "others than the owner may write in {place}. {RULE}")?;
            }
            Fault::Missing(place) => write!(f, "{} does not exist", quoted(place))?,
            Fault::TooLong(place) => {
                let place = quoted(place);
                write!(f, "its real path {place} is too long for the system")?;
            }
            Fault::NotSocket(place) => write!(f, "{} is not a socket", quoted(place))?,
            Fault::Moved => f.write_str("the way to it changed while Pitu looked. Reload again")?,
            Fault::OtherNumber(_) => {}
        }
        f.write_str(match self.instead {
            Instead::LastFolder => ". The site keeps the last folder that worked.",
            Instead::LastRelease(port) => {
                return write!(f, ". The site keeps the last release on port {port}.");
            }
            Instead::LastProgram => ". The site keeps the last folder and socket that worked.",
            Instead::OnlyFiles => {
                ". The site keeps the files of the last folder that worked, and answers the \
                 rest with 502 until a reload finds this solved."
            }
            Instead::Nothing => ". The site answers with 502 until a reload finds this solved.",
            Instead::Application => ". The application gets these requests.",
            Instead::Processes(all) => {
                return write!(f, ". Both have {all} until a reload finds this solved.");
            }
        })
    }
}

/// Where a socket is, after every link was followed. PHP-FPM can be away, and then only the
/// socket itself may be missing.
///
/// The socket decides as whom PHP runs. So every folder and link on the way has to belong to the
/// administrator or to `own`, the user of Pitu, and nobody else may write there. Then nobody else
/// can change this way later, and Pitu does not have to look again at each connection.
///
/// The folders down to `above` are taken as they are.
fn place_of(socket: &Path, own: u32, above: Option<&Path>) -> Result<PathBuf, Fault> {
    let check = |place: &Path, facts: &fs::Metadata| {
        let is_link = facts.is_symlink();
        let is_above = above.is_some_and(|above| above.starts_with(place));
        // Whoever has the socket cannot put another one there.
        if is_above || !(is_link || facts.is_dir()) {
            return Ok(());
        }
        let owner = facts.uid();
        if owner != ROOT && owner != own {
            return Err(Fault::Owned(place.to_owned(), owner));
        }
        // The mode of a link means nothing. A right from an access list shows as one of the group.
        if !is_link && facts.mode() & 0o022 != 0 {
            return Err(Fault::Writable(place.to_owned()));
        }
        Ok(())
    };
    let root = Path::new("/");
    check(root, &fs::symlink_metadata(root)?)?;
    let place = follow(socket, |place, is_last| {
        let facts = match fs::symlink_metadata(place) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                // Whoever makes a missing folder decides whose it is, so that has to be there.
                return if is_last {
                    Ok(None)
                } else {
                    Err(Fault::Missing(place.to_owned()))
                };
            }
            facts => facts?,
        };
        check(place, &facts)?;
        Ok(Some(facts))
    })?;
    // The limit of the configuration is only for the path as it is written.
    if SocketAddr::from_pathname(&place).is_err() {
        return Err(Fault::TooLong(place));
    }
    let is_other = |facts: fs::Metadata| !facts.file_type().is_socket();
    if fs::symlink_metadata(&place).is_ok_and(is_other) {
        return Err(Fault::NotSocket(place));
    }
    Ok(place)
}

/// The `id` of each site that a configuration gives a socket, by the place of that.
#[derive(Debug, Default)]
struct Owners(HashMap<PathBuf, Vec<String>>);

impl Owners {
    /// `places` has where the socket of each site is.
    fn new(config: &Config, places: &[Option<Result<PathBuf, Fault>>]) -> Self {
        let mut owners = Self::default();
        for (site, place) in config.sites.iter().zip(places) {
            if let (Some(php), Some(place)) = (&site.php, place) {
                // It belongs to this site, whether that can use it or not.
                let place = place.as_ref().unwrap_or(&php.socket).clone();
                let owners = owners.0.entry(place).or_default();
                owners.push(site.id().into_owned());
            }
        }
        owners
    }

    fn is_given_away(&self, socket: &Path, site: &Site) -> bool {
        let owners = self.0.get(socket);
        owners.is_some_and(|owners| owners.iter().all(|id| !site.has_id(id)))
    }
}

/// What the sites say about the processes at one socket.
#[derive(Debug)]
struct Pool {
    /// The first of these sites, and what it says.
    first: (String, Option<u32>),
    smallest: Option<u32>,
}

/// What a configuration says about the processes at each socket, by the place of that.
#[derive(Debug, Default)]
struct Pools(HashMap<PathBuf, Pool>);

impl Pools {
    /// `places` has where the socket of each site is.
    fn new(config: &Config, places: &[Option<Result<PathBuf, Fault>>]) -> Self {
        let mut pools = Self::default();
        for (site, php, place) in with_socket(config, places) {
            let pool = pools.0.entry(place.clone()).or_insert_with(|| Pool {
                first: (site.id().into_owned(), php.processes),
                smallest: None,
            });
            pool.smallest = [pool.smallest, php.processes].into_iter().flatten().min();
        }
        pools
    }

    /// The sites that disagree with the first one at their socket. The configuration compares
    /// only the paths as they are written, and a link is another path.
    fn problems(&self, config: &Config, places: &[Option<Result<PathBuf, Fault>>]) -> Vec<Problem> {
        let sites = with_socket(config, places).filter_map(|(site, php, place)| {
            let pool = self.0.get(place)?;
            let (first, processes) = &pool.first;
            (php.processes != *processes).then_some(())?;
            Some(Problem {
                site: site.id().into_owned(),
                what: Part::Socket,
                path: php.socket.clone(),
                fault: Fault::OtherNumber(first.clone()),
                instead: Instead::Processes(pool.smallest?),
            })
        });
        sites.collect()
    }
}

/// Each site with a socket that can be used, and where that is.
fn with_socket<'a>(
    config: &'a Config,
    places: &'a [Option<Result<PathBuf, Fault>>],
) -> impl Iterator<Item = (&'a Site, &'a Php, &'a PathBuf)> {
    let sites = config.sites.iter().zip(places);
    sites.filter_map(|(site, place)| {
        let place = place.as_ref()?.as_ref().ok()?;
        Some((site, site.php.as_ref()?, place))
    })
}

/// The open folders of one site.
#[derive(Debug, Clone)]
pub struct OfSite {
    public: Arc<Folder>,
    storage: Option<Arc<Folder>>,
    /// The application that goes with this public folder.
    port: Option<u16>,
    /// The one in the configuration. Another one while the site keeps its last release.
    configured_port: Option<u16>,
    /// The socket of the PHP-FPM that runs the program in `public`, if there is one.
    socket: Option<PathBuf>,
    /// The queue at that socket, if the configuration knows how many processes there are.
    turns: Option<Arc<Turns>>,
    /// Answers read ahead for this site, even when it shares a socket.
    pub(crate) ahead: Option<Arc<Gauge>>,
}

impl OfSite {
    /// Whether the public folder contains a link for uploads, even a broken one.
    ///
    /// # Errors
    ///
    /// Returns the system error if the name cannot be checked.
    pub fn storage_link(&self) -> io::Result<bool> {
        match statat(&self.public.handle, "storage", AtFlags::SYMLINK_NOFOLLOW) {
            Ok(facts) => Ok(FileType::from_raw_mode(facts.st_mode) == FileType::Symlink),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// The folder with the program and the socket of its PHP-FPM. They come from the same
    /// configuration, also when a later one has a problem.
    pub fn program(&self) -> Option<(&Arc<Folder>, &Path)> {
        Some((&self.public, self.socket.as_deref()?))
    }

    /// Where a request waits for a process of that PHP-FPM.
    pub fn turns(&self) -> Option<&Arc<Turns>> {
        self.turns.as_ref()
    }

    /// The folder in which a file has to be.
    pub fn holding(&self, wanted: &Wanted) -> Option<&Arc<Folder>> {
        if wanted.in_storage {
            self.storage.as_ref()
        } else {
            Some(&self.public)
        }
    }
}

/// Open one folder. The same one is open only once, however many revisions have it. One with
/// another path is not the same: PHP gets the path.
fn folder(path: &Path, has_php: bool, last: Option<&Arc<Folder>>) -> Result<Arc<Folder>, Fault> {
    let folder = Folder::open(path)?;
    if has_php {
        folder.check_program()?;
    }
    let same = last.filter(|last| last.id == folder.id && last.real == folder.real);
    Ok(same.map_or_else(|| Arc::new(folder), Arc::clone))
}

/// The open folders of all sites of one configuration.
#[derive(Debug, Default)]
pub struct Folders {
    /// By the `id` of the site.
    sites: HashMap<String, OfSite>,
    owners: Owners,
    /// The queue at each socket, and the number of its processes.
    queues: HashMap<PathBuf, (Arc<Turns>, usize)>,
    /// Every queue that somebody can still have, also from older configurations. A socket that
    /// comes back has the same one, because its processes can still be busy.
    known: HashMap<PathBuf, Weak<Turns>>,
    /// A site can come back while its old answers still wait.
    ahead: HashMap<String, Weak<Gauge>>,
    /// See [`Folders::trusting`].
    above: Option<PathBuf>,
    problems: Vec<Problem>,
}

impl Folders {
    /// Without folders, for a first [`open`](Self::open) that takes the folders down to `above`
    /// as they are on the way to a socket. A test has its sockets where everybody may write.
    /// This is not a setting.
    pub(crate) fn trusting(above: PathBuf) -> Self {
        Self {
            above: Some(above),
            ..Self::default()
        }
    }

    /// Open the folders of a configuration. A site whose folder or socket cannot be used keeps
    /// what it has in `last`, if there is something, and the other sites do not notice.
    pub fn open(config: &Config, last: &Self) -> Self {
        Self::open_while(config, last, || {})
    }

    /// `between` runs after Pitu looked for the sockets and before it opens the folders, where
    /// a test can move a link.
    fn open_while(config: &Config, last: &Self, mut between: impl FnMut()) -> Self {
        let mut folders = Self::try_open(config, last, &mut between);
        for _ in 1..TRIES {
            let has_moved = |problem: &Problem| matches!(problem.fault, Fault::Moved);
            if !folders.problems.iter().any(has_moved) {
                break;
            }
            // First, because there are only as many open files as two revisions need.
            drop(folders);
            folders = Self::try_open(config, last, &mut between);
        }
        folders
    }

    /// The queue at a socket that a site uses, if somebody said how many processes it has.
    fn queue(&mut self, socket: &Path, pools: &Pools, last: &Self) -> Option<Arc<Turns>> {
        let processes = match pools.0.get(socket) {
            Some(pool) => usize::try_from(pool.smallest?).unwrap_or(usize::MAX),
            // The site keeps the last one, and the new number is not for that.
            None => last.queues.get(socket)?.1,
        };
        let (turns, _) = self.queues.entry(socket.to_owned()).or_insert_with(|| {
            let known = last.known.get(socket).and_then(Weak::upgrade);
            let turns = known.unwrap_or_else(|| Arc::new(Turns::new(processes)));
            (turns, processes)
        });
        Some(Arc::clone(turns))
    }

    /// Give each queue its number. Only for when this configuration is in use, because a queue
    /// belongs to the last one too.
    pub(crate) fn use_numbers(&self) {
        for (turns, processes) in self.queues.values() {
            turns.resize(*processes);
        }
    }

    fn next(&self) -> Self {
        let alive = self
            .ahead
            .iter()
            .filter(|(_, count)| count.strong_count() > 0);
        Self {
            ahead: alive
                .map(|(id, count)| (id.clone(), count.clone()))
                .collect(),
            above: self.above.clone(),
            ..Self::default()
        }
    }

    fn ahead(&mut self, id: &str) -> Arc<Gauge> {
        let known = self.ahead.entry(id.to_owned()).or_default();
        let count = known.upgrade().unwrap_or_default();
        *known = Arc::downgrade(&count);
        count
    }

    fn try_open(config: &Config, last: &Self, between: &mut impl FnMut()) -> Self {
        let mut folders = last.next();
        let own = geteuid().as_raw();
        let place_of = |socket: &Path| place_of(socket, own, last.above.as_deref());
        let place = |site: &Site| site.php.as_ref().map(|php| place_of(&php.socket));
        let places: Vec<_> = config.sites.iter().map(place).collect();
        let owners = Owners::new(config, &places);
        let ports = config.sites.iter().flat_map(Site::ports).collect();
        let pools = Pools::new(config, &places);
        folders.problems = pools.problems(config, &places);
        between();
        for (site, found) in config.sites.iter().zip(places) {
            let Some(path) = &site.public else { continue };
            let before = last.of(site);
            let id = site.id();
            let has_php = site.php.is_some();
            let mut problem = |what, path: &Path, fault, instead| {
                folders.problems.push(Problem {
                    site: id.to_string(),
                    what,
                    path: path.to_owned(),
                    fault,
                    instead,
                });
            };
            let public = before.map(|before| &before.public);
            let folder_now = folder(path, has_php, public);
            // A deploy in between would give the new program the socket of the last release.
            let socket = match (found.transpose(), place(site)) {
                (Ok(Some(first)), Some(Ok(again))) if first != again => Err(Fault::Moved),
                (Ok(Some(_)), Some(Err(fault))) => Err(fault),
                (found, _) => found,
            };
            let (public, socket, port) = match (folder_now, socket) {
                (Ok(folder), Ok(socket)) => (folder, socket, site.port),
                // The new socket can lead to another user or another version of PHP, so the old
                // program does not go there. The new one does not go to the old socket either.
                (folder, socket) => {
                    let last = before.and_then(|before| before.socket.clone());
                    let last = last.filter(|last| {
                        has_php
                            && public.is_some_and(|public| public.has_program_at_path())
                            && !owners.is_given_away(last, site)
                            && place_of(last).is_ok_and(|place| place == *last)
                    });
                    let instead = Instead::for_public(site, before, last.as_deref(), &ports);
                    if let Err(fault) = folder {
                        problem(Part::Public, path, fault, instead);
                    }
                    if let (Err(fault), Some(php)) = (socket, &site.php) {
                        problem(Part::Socket, &php.socket, fault, instead);
                    }
                    let Some(public) = public else { continue };
                    let port = match instead {
                        Instead::Application => continue,
                        Instead::LastRelease(port) => Some(port),
                        _ => site.port,
                    };
                    (Arc::clone(public), last, port)
                }
            };
            let storage = site.storage.as_ref().and_then(|path| {
                let last = before.and_then(|before| before.storage.as_ref());
                folder(path, false, last).map_or_else(
                    |fault| {
                        let instead = last.map_or(Instead::Application, |_| Instead::LastFolder);
                        problem(Part::Storage, path, fault, instead);
                        last.cloned()
                    },
                    Some,
                )
            });
            let of_site = OfSite {
                ahead: socket.as_ref().map(|_| folders.ahead(&id)),
                public,
                storage,
                port,
                configured_port: site.port,
                turns: socket
                    .as_ref()
                    .and_then(|socket| folders.queue(socket, &pools, last)),
                socket,
            };
            folders.sites.insert(id.into_owned(), of_site);
        }
        folders.owners = owners;
        let known = last
            .known
            .iter()
            .filter(|(_, turns)| turns.strong_count() > 0);
        folders.known = known
            .map(|(socket, turns)| (socket.clone(), Weak::clone(turns)))
            .collect();
        for (socket, (turns, _)) in &folders.queues {
            folders.known.insert(socket.clone(), Arc::downgrade(turns));
        }
        folders
    }

    /// Build the routes with the ports of the releases that will serve the files.
    pub(crate) fn use_ports(&self, config: &mut Config) {
        for site in &mut config.sites {
            if let Some(folders) = self.of(site) {
                site.port = folders.port;
            }
        }
    }

    /// Whether the site has this port, or gets it when its new public folder works.
    pub(crate) fn has_port(&self, site: &Site, port: Option<u16>) -> bool {
        let gets = |of_site: &OfSite| of_site.configured_port == port;
        // Every new connection asks this about all sites, and most of them need no look.
        site.port == port
            || (site.public.is_some() && self.of(site).is_some_and(gets))
            || port.is_some_and(|port| site.paths.iter().any(|rule| rule.port() == Some(port)))
    }

    /// Whether this configuration gives a socket that `site` had to other sites only. One that
    /// nobody has is fine, because its PHP-FPM can still finish requests.
    pub fn is_given_away(&self, socket: &Path, site: &Site) -> bool {
        self.owners.is_given_away(socket, site)
    }

    /// An older request can still have the folder after a site or release is gone.
    pub(crate) fn keeps(&self, id: &str, folder: &Weak<Folder>) -> bool {
        self.sites
            .get(id)
            .is_some_and(|site| Arc::as_ptr(&site.public) == folder.as_ptr())
    }

    /// Those of one site, if it has a public one that works.
    pub fn of(&self, site: &Site) -> Option<&OfSite> {
        self.sites.get(&*site.id())
    }

    /// What the operator should know.
    pub fn problems(&self) -> &[Problem] {
        &self.problems
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::io::Read;
    use std::os::unix::fs::{PermissionsExt, chown, lchown, symlink};
    use std::os::unix::net::UnixListener;

    use super::*;
    use crate::files::path::find;

    /// A folder of one test, which is gone after it.
    struct Place(PathBuf);

    impl Place {
        fn new(test: &str) -> Self {
            let name = format!("pitu-{test}-{}", std::process::id());
            let place = std::env::temp_dir().join(name);
            fs::create_dir_all(&place).unwrap();
            Self(place.canonicalize().unwrap())
        }

        fn folder(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn write(&self, name: &str, text: &str) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    /// A socket stays when nobody listens any more.
    fn leave_socket(path: &Path) {
        drop(UnixListener::bind(path).unwrap());
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn read(folder: &Folder, path: &str) -> Option<String> {
        let (mut file, facts) = folder.file(&find(path, false).unwrap()).unwrap()?;
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(facts.length, text.len() as u64);
        Some(text)
    }

    #[test]
    fn a_file_is_found_and_nothing_else_is_one() {
        let place = Place::new("found");
        let public = place.folder("public");
        place.write("public/a.css", "a");
        place.write("public/build/assets/b.js", "bb");
        place.write("public/empty.txt", "");
        place.folder("public/folder.d");
        let _socket = UnixListener::bind(public.join("s.sock")).unwrap();
        let folder = Folder::open(&public).unwrap();
        assert_eq!(read(&folder, "/a.css").unwrap(), "a");
        assert_eq!(read(&folder, "/build/assets/b.js").unwrap(), "bb");
        assert_eq!(read(&folder, "/empty.txt").unwrap(), "");
        for path in [
            "/c.css",
            "/folder.d",
            "/a.css/b.css",
            "/no/a.css",
            "/s.sock",
        ] {
            assert!(read(&folder, path).is_none(), "{path}");
        }
    }

    #[test]
    fn the_same_file_in_two_releases_is_not_the_same() {
        let place = Place::new("twins");
        let [one, two] = ["1", "2"].map(|release| {
            place.write(&format!("{release}/app.js"), "same");
            let folder = Folder::open(&place.0.join(release)).unwrap();
            let found = folder.file(&find("/app.js", false).unwrap()).unwrap();
            found.unwrap().1
        });
        assert_eq!(one.length, two.length);
        assert_ne!(one.id, two.id);
    }

    #[test]
    fn no_link_is_followed() {
        let place = Place::new("links");
        let public = place.folder("public");
        place.write("secret.txt", "secret");
        place.write("outside/a.txt", "secret");
        place.write("public/inside.txt", "inside");
        for (target, link) in [
            ("../secret.txt", "relative.txt"),
            ("inside.txt", "same.txt"),
            ("missing.txt", "nowhere.txt"),
            ("loop.txt", "loop.txt"),
            ("../outside", "folder"),
            ("/", "root"),
        ] {
            symlink(target, public.join(link)).unwrap();
        }
        symlink(place.0.join("secret.txt"), public.join("absolute.txt")).unwrap();
        let folder = Folder::open(&public).unwrap();
        for path in [
            "/relative.txt",
            "/same.txt",
            "/nowhere.txt",
            "/loop.txt",
            "/absolute.txt",
            "/folder/a.txt",
            "/root/etc/hosts.txt",
        ] {
            assert!(read(&folder, path).is_none(), "{path}");
        }
        assert_eq!(read(&folder, "/inside.txt").unwrap(), "inside");
    }

    #[test]
    fn a_file_without_the_right_to_read_it_is_an_error() {
        // The administrator may read everything.
        if geteuid().is_root() {
            return;
        }
        let place = Place::new("rights");
        let public = place.folder("public");
        place.write("public/a.txt", "a");
        let closed = fs::Permissions::from_mode(0o000);
        fs::set_permissions(public.join("a.txt"), closed).unwrap();
        let folder = Folder::open(&public).unwrap();
        let error = folder.file(&find("/a.txt", false).unwrap()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_folder_without_the_right_to_go_into_it_does_not_replace_the_last_one() {
        // The administrator may go everywhere.
        if geteuid().is_root() {
            return;
        }
        let place = Place::new("search");
        place.write("releases/1/public/a.txt", "one");
        place.write("releases/2/public/a.txt", "two");
        let current = place.0.join("current");
        symlink("releases/1", &current).unwrap();
        let public = current.join("public");
        let text = format!(
            "[[sites]]\nhost = 'shop'\nport = 1\npublic = '{}'\n",
            public.display()
        );
        let config = Config::parse(&text).unwrap();
        let first = Folders::open(&config, &Folders::default());
        assert!(first.problems().is_empty(), "{:?}", first.problems());

        fs::remove_file(&current).unwrap();
        symlink("releases/2", &current).unwrap();
        let rights = |mode| {
            let rights = fs::Permissions::from_mode(mode);
            fs::set_permissions(place.0.join("releases/2/public"), rights).unwrap();
        };
        for mode in [0o600, 0o400, 0o000] {
            rights(mode);
            let next = Folders::open(&config, &first);
            // Or the folder of this test could not be deleted.
            rights(0o700);
            let [problem] = next.problems() else {
                panic!("{mode:o}: {:?}", next.problems());
            };
            let expected = "is not used: the user of Pitu has no right to open it. The site \
                            keeps the last release on port 1.";
            assert!(problem.to_string().ends_with(expected), "{problem}");
            let folder = &next.of(&config.sites[0]).unwrap().public;
            assert_eq!(read(folder, "/a.txt").unwrap(), "one", "{mode:o}");
        }
        let next = Folders::open(&config, &first);
        let folder = &next.of(&config.sites[0]).unwrap().public;
        assert_eq!(read(folder, "/a.txt").unwrap(), "two");
    }

    #[test]
    fn the_folder_stays_when_its_link_moves() {
        let place = Place::new("moves");
        place.write("releases/1/public/a.txt", "one");
        place.write("releases/2/public/a.txt", "two");
        let current = place.0.join("current");
        symlink("releases/1", &current).unwrap();
        let first = Folder::open(&current.join("public")).unwrap();
        fs::remove_file(&current).unwrap();
        symlink("releases/2", &current).unwrap();
        assert_eq!(read(&first, "/a.txt").unwrap(), "one");
        let second = Folder::open(&current.join("public")).unwrap();
        assert_eq!(read(&second, "/a.txt").unwrap(), "two");
        // An old release that is deleted has no files, and nothing takes its place.
        fs::remove_dir_all(place.0.join("releases/1")).unwrap();
        place.write("releases/1/public/a.txt", "other");
        assert!(read(&first, "/a.txt").is_none());
    }

    #[test]
    fn the_way_is_found_through_every_kind_of_link() {
        let place = Place::new("way");
        let real = place.folder("releases/1/public");
        symlink("releases/1", place.0.join("current")).unwrap();
        symlink(place.0.join("current"), place.0.join("absolute")).unwrap();
        symlink("../current/../1/public", place.0.join("releases/up")).unwrap();
        let own = geteuid().as_raw();
        for path in ["current/public", "absolute/public", "releases/up"] {
            let way = Way::to(&place.0.join(path), own).unwrap();
            assert_eq!(way.real, real, "{path}");
        }
        symlink("loop", place.0.join("loop")).unwrap();
        assert!(Way::to(&place.0.join("loop"), own).is_err());
    }

    /// The numbers of the users cannot be changed in a test, so this one takes the part of
    /// another user for Pitu.
    #[test]
    fn a_folder_and_its_way_that_belong_to_one_user_are_fine() {
        let place = Place::new("owner");
        let public = place.folder("site/public");
        let user = fs::metadata(&public).unwrap().uid();
        if user == ROOT {
            return;
        }
        let pitu = user + 1;
        let way = Way::to(&public, pitu).unwrap();
        // On macOS, the folder for temporary files belongs to the user as well.
        let (first, owner) = way.owner.as_ref().unwrap();
        assert!(public.starts_with(first));
        assert_eq!(*owner, user);
        assert!(way.check(user).is_ok());
        for other in [ROOT, pitu, user + 2] {
            assert!(matches!(way.check(other), Err(Fault::OtherOwner { .. })));
        }
        // Whoever runs Pitu, or everything, decides alone.
        let way = Way::to(&public, user).unwrap();
        assert_eq!(way.owner, None);
        assert!(way.check(pitu).is_ok());
    }

    /// Whoever finds this line in the log looks for it there.
    #[test]
    fn the_guide_has_the_line_about_another_owner() {
        let problem = Problem {
            site: "shop".into(),
            what: Part::Public,
            path: "/home/deploy/shop/current/public".into(),
            fault: Fault::OtherOwner {
                real: "/home/deploy/shop/releases/7/public".into(),
                last: ROOT,
                place: "/home/deploy".into(),
                owner: 1001,
            },
            instead: Instead::Application,
        };
        let reason = problem.access_problem().unwrap();
        assert!(reason.contains("UID 1001") && reason.contains("UID 0"));
        assert!(!reason.contains("Give both the same owner"));
        let guide = include_str!("../../../../docs/guides/files.md");
        assert!(guide.contains(&format!("\n{problem}\n")), "{problem}");
        let problem = Problem {
            site: "shop".into(),
            what: Part::Socket,
            path: "/run/php/shop.sock".into(),
            fault: Fault::Owned("/run/php".into(), 33),
            instead: Instead::Nothing,
        };
        let reason = problem.access_problem().unwrap();
        assert!(reason.contains("/run/php") && reason.contains("UID 33"));
        let guide = include_str!("../../../../docs/guides/php.md");
        assert!(guide.contains(&format!("\n{problem}\n")), "{problem}");
    }

    #[test]
    fn a_link_of_a_user_does_not_lead_to_the_folder_of_another_one() {
        let place = Place::new("foreign");
        let user = fs::metadata(&place.0).unwrap().uid();
        if user == ROOT {
            return;
        }
        // It belongs to the administrator on every system.
        symlink("/usr", place.0.join("public")).unwrap();
        let way = Way::to(&place.0.join("public"), user + 1).unwrap();
        assert_eq!(way.real, Path::new("/usr"));
        let fault = way.check(fs::metadata("/usr").unwrap().uid()).unwrap_err();
        let first = way.owner.as_ref().unwrap().0.display().to_string();
        let problem = Problem {
            site: "shop".into(),
            what: Part::Public,
            path: "/srv/shop/public".into(),
            fault,
            instead: Instead::Application,
        };
        assert_eq!(
            problem.to_string(),
            format!(
                "Site shop: the public folder \"/srv/shop/public\" is not used: \"/usr\" belongs \
                 to user 0, but the way to it to user {user}, who has \"{first}\". Give both the \
                 same owner. The application gets these requests."
            )
        );
    }

    #[test]
    fn the_folder_of_a_whole_application_is_refused() {
        for name in OF_APPLICATIONS {
            let place = Place::new(&format!("whole-{}", name.trim_start_matches('.')));
            place.write(&format!("shop/{name}"), "");
            let shop = place.folder("shop");
            let fault = Folder::open(&shop).unwrap_err();
            assert!(matches!(fault, Fault::Application(found) if found == name));
            assert!(Folder::open(&place.folder("shop/public")).is_ok());
        }
    }

    fn config(place: &Place, names: &[(&str, &str)]) -> Config {
        let mut text = "[[sites]]\nhost = 'example.com'\nport = 8001\n".to_owned();
        for (key, folder) in names {
            writeln!(text, "{key} = {:?}", place.0.join(folder)).unwrap();
        }
        Config::parse(&text).unwrap()
    }

    #[test]
    fn a_site_keeps_the_last_folder_that_worked() {
        let place = Place::new("keeps");
        place.folder("one");
        place.folder("files");
        let both = config(&place, &[("public", "one"), ("storage", "files")]);
        let first = Folders::open(&both, &Folders::default());
        assert!(first.problems().is_empty());
        let site = first.of(&both.sites[0]).unwrap();

        // Nothing changed, so nothing is open twice.
        let again = Folders::open(&both, &first);
        let same = again.of(&both.sites[0]).unwrap();
        assert!(Arc::ptr_eq(&site.public, &same.public));
        assert!(Arc::ptr_eq(
            site.storage.as_ref().unwrap(),
            same.storage.as_ref().unwrap()
        ));

        let broken = config(&place, &[("public", "none"), ("storage", "none")]);
        let kept = Folders::open(&broken, &first);
        let of_kept = kept.of(&broken.sites[0]).unwrap();
        assert!(Arc::ptr_eq(&site.public, &of_kept.public));
        assert!(of_kept.storage.is_some());
        let texts: Vec<_> = kept.problems().iter().map(ToString::to_string).collect();
        assert_eq!(texts.len(), 2);
        assert!(texts[0].contains("it does not exist"), "{texts:?}");
        assert!(texts[1].contains("keeps the last folder"), "{texts:?}");

        // Without one that worked, the application has everything.
        let none = Folders::open(&broken, &Folders::default());
        assert!(none.of(&broken.sites[0]).is_none());
        // And a key that is gone is gone.
        let without = config(&place, &[("public", "one")]);
        let without_storage = Folders::open(&without, &first);
        let of_site = without_storage.of(&without.sites[0]).unwrap();
        assert!(of_site.storage.is_none());
        let plain = config(&place, &[]);
        assert!(Folders::open(&plain, &first).of(&plain.sites[0]).is_none());
    }

    #[test]
    fn a_path_port_of_another_site_cannot_keep_serving_an_old_folder() {
        let place = Place::new("path-port");
        place.folder("one");
        let initial = config(&place, &[("public", "one")]);
        let first = Folders::open(&initial, &Folders::default());
        assert!(first.of(&initial.sites[0]).is_some());
        let next = Config::parse(&format!(
            "[[sites]]\nhost = 'example.com'\nport = 8002\npublic = {:?}\n\
             [[sites]]\nhost = 'other.example.com'\nport = 8003\n\
             [[sites.paths]]\nprefix = '/app'\nport = 8001",
            place.0.join("missing")
        ))
        .unwrap();
        let folders = Folders::open(&next, &first);
        assert!(folders.of(&next.sites[0]).is_none());
    }

    #[test]
    fn a_socket_has_one_place_until_the_next_reload() {
        let place = Place::new("sock");
        let at = |name: &str| place.0.join(name);
        place.folder("r/1");
        place.folder("r/2");
        leave_socket(&at("r/1/a"));
        place.write("r/1/file", "");
        let link = |target: &str, name: &str| symlink(target, at(name)).unwrap();
        link("r/1", "now");
        link("r/3", "gone");
        link("now/a", "l1");
        link("../r/2/b", "r/l2");
        link("r/l2", "l3");
        link("ring", "ring");
        let own = geteuid().as_raw();
        let place_of = |socket: &Path| place_of(socket, own, Some(&place.0));
        for (socket, expected) in [
            ("r/1/a", "r/1/a"),
            ("now/a", "r/1/a"),
            // PHP-FPM is away.
            ("now/b", "r/1/b"),
            // The socket itself is a link, and the last one leads to nothing.
            ("l1", "r/1/a"),
            ("l3", "r/2/b"),
        ] {
            assert_eq!(place_of(&at(socket)).unwrap(), at(expected), "{socket}");
        }
        for (socket, missing) in [("now/run/b", "r/1/run"), ("gone/a", "r/3")] {
            let fault = place_of(&at(socket)).unwrap_err();
            assert!(matches!(fault, Fault::Missing(place) if place == at(missing)));
        }
        assert!(matches!(place_of(&at("ring")), Err(Fault::Unreadable(_))));
        for other in ["r/1/file", "r/1"] {
            let fault = place_of(&at(other)).unwrap_err();
            assert!(matches!(fault, Fault::NotSocket(place) if place == at(other)));
        }
        // The system does not take the real path.
        let long = "long".repeat(25);
        place.folder(&long);
        link(&long, "short");
        let fault = place_of(&at("short/a")).unwrap_err();
        assert!(matches!(fault, Fault::TooLong(place) if place == at(&long).join("a")));
    }

    /// Whoever could change the way to a socket could let PHP run as the user of another site.
    #[test]
    fn only_root_and_pitu_decide_where_a_socket_is() {
        let place = Place::new("rule");
        let at = |name: &str| place.0.join(name);
        let mode = |name: &str, mode| {
            fs::set_permissions(at(name), fs::Permissions::from_mode(mode)).unwrap();
        };
        for name in ["good", "good/deep", "loose", "loose/deep", "group"] {
            place.folder(name);
            mode(name, 0o755);
        }
        for (target, name) in [
            ("../loose/deep/a", "good/link"),
            ("../loose/back", "good/around"),
            ("../good/a", "loose/back"),
            ("loose/deep", "folder"),
            ("good/deep/a", "good-link"),
        ] {
            symlink(target, at(name)).unwrap();
        }
        mode("group", 0o775);
        // As /tmp has it.
        mode("loose", 0o1777);
        // The socket belongs to its site, and everybody may open this one.
        leave_socket(&at("good/a"));
        mode("good/a", 0o777);
        let own = geteuid().as_raw();
        for (socket, first) in [
            ("good/a", None),
            ("good/missing", None),
            ("good/deep/a", None),
            ("good-link", None),
            ("loose/a", Some("loose")),
            ("loose/missing", Some("loose")),
            ("group/a", Some("group")),
            // The folder around the socket is good, and the one above it is not.
            ("loose/deep/a", Some("loose")),
            // Each link counts, also one that comes back to a good folder.
            ("good/link", Some("loose")),
            ("good/around", Some("loose")),
            ("folder/a", Some("loose")),
        ] {
            let found = place_of(&at(socket), own, Some(&place.0));
            match first {
                None => assert!(found.is_ok(), "{socket}: {found:?}"),
                Some(first) => {
                    let fault = found.unwrap_err();
                    let is_first = matches!(&fault, Fault::Writable(place) if *place == at(first));
                    assert!(is_first, "{socket}: {fault:?}");
                }
            }
        }

        // The administrator can give a folder and a link away. For anybody else, another user
        // takes the part of Pitu.
        let (own, first) = if own == ROOT {
            chown(at("good/deep"), Some(4_321), None).unwrap();
            lchown(at("good-link"), Some(4_321), None).unwrap();
            (own, "good/deep")
        } else {
            (own + 1, "good")
        };
        for (socket, first) in [("good/deep/a", first), ("good-link", "good-link")] {
            let fault = place_of(&at(socket), own, Some(&place.0)).unwrap_err();
            let is_first = matches!(&fault, Fault::Owned(place, _) if *place == at(first));
            assert!(is_first, "{socket}: {fault:?}");
        }
        // Without an exception for a test, it begins at the top.
        for (socket, is_good) in [("/none", true), ("/usr/none", true), ("/tmp/none", false)] {
            assert_eq!(
                place_of(Path::new(socket), own, None).is_ok(),
                is_good,
                "{socket}"
            );
        }
    }

    #[test]
    fn a_site_keeps_its_socket_only_while_that_is_safe() {
        let place = Place::new("keep");
        for name in ["one", "good", "loose"] {
            place.folder(name);
        }
        place.write("one/index.php", "");
        let mode = |name: &str, mode| {
            let mode = fs::Permissions::from_mode(mode);
            fs::set_permissions(place.0.join(name), mode).unwrap();
        };
        mode("good", 0o755);
        mode("loose", 0o777);
        let config = |socket: &str| {
            let (folder, socket) = (place.0.join("one"), place.0.join(socket));
            let text = format!(
                "[[sites]]\nhost = 'shop'\npublic = {folder:?}\nphp = {{ socket = {socket:?} }}\n"
            );
            Config::parse(&text).unwrap()
        };
        let socket = |folders: &Folders| {
            let site = &config("good/a").sites[0];
            let program = folders.of(site).and_then(OfSite::program);
            program.map(|(_, socket)| socket.to_owned())
        };
        let trusting = Folders::trusting(place.0.clone());
        let first = Folders::open(&config("good/a"), &trusting);
        assert_eq!(socket(&first), Some(place.0.join("good/a")));
        let words = |folders: &Folders| folders.problems()[0].to_string();
        let kept = Folders::open(&config("loose/a"), &first);
        assert_eq!(socket(&kept), Some(place.0.join("good/a")));
        assert!(words(&kept).ends_with("keeps the last folder and socket that worked."));
        // It had nothing before.
        let none = Folders::open(&config("loose/a"), &trusting);
        assert_eq!(socket(&none), None);
        assert!(words(&none).ends_with("answers with 502 until a reload finds this solved."));
        // The last one is not safe any more either.
        mode("good", 0o775);
        for next in ["loose/a", "good/a"] {
            assert_eq!(socket(&Folders::open(&config(next), &kept)), None, "{next}");
        }
        mode("good", 0o755);
        assert!(socket(&Folders::open(&config("good/a"), &kept)).is_some());
    }

    /// The configuration compares only what is written in it.
    #[test]
    fn two_names_of_one_socket_have_one_queue_and_the_smaller_number() {
        let place = Place::new("names");
        place.write("one/index.php", "");
        leave_socket(&place.0.join("s"));
        symlink("s", place.0.join("link")).unwrap();
        let trusting = Folders::trusting(place.0.clone());
        for (first, second, expected) in [
            (Some(2), Some(2), None),
            (None, None, None),
            (Some(1), None, Some(1)),
            (None, Some(1), Some(1)),
            (Some(1), Some(3), Some(1)),
            (Some(3), Some(1), Some(1)),
        ] {
            let site = |host: &str, socket: &str, processes: Option<u32>| {
                let (public, socket) = (place.0.join("one"), place.0.join(socket));
                let more = processes.map_or(String::new(), |all| format!(", processes = {all}"));
                format!(
                    "[[sites]]\nhost = '{host}'\npublic = {public:?}\n\
                     php = {{ socket = {socket:?}{more} }}\n"
                )
            };
            let text = site("a", "s", first) + &site("b", "link", second);
            let config = Config::parse(&text).unwrap();
            let folders = Folders::open(&config, &trusting);
            let turns = [0, 1].map(|at| folders.of(&config.sites[at]).unwrap().turns());
            let found: Vec<_> = folders.problems().iter().map(ToString::to_string).collect();
            let Some(expected) = expected else {
                assert!(found.is_empty(), "{found:?}");
                assert_eq!(turns.map(|turns| turns.is_some()), [first.is_some(); 2]);
                continue;
            };
            let [Some(one), Some(other)] = turns else {
                panic!("{first:?} and {second:?}: {turns:?}");
            };
            assert!(Arc::ptr_eq(one, other));
            assert_eq!(one.processes(), expected);
            let line = format!(
                "Site b: processes is not the same as for site a, and {:?} is the same socket. \
                 Both have {expected} until a reload finds this solved.",
                place.0.join("link").to_str().unwrap()
            );
            assert_eq!(found, [line]);
        }
    }

    #[test]
    fn a_site_that_is_gone_is_forgotten_when_its_last_answer_is() {
        let place = Place::new("ahead");
        place.write("one/index.php", "");
        leave_socket(&place.0.join("s"));
        let (public, socket) = (place.0.join("one"), place.0.join("s"));
        let site = format!(
            "[[sites]]\nhost = 'shop'\npublic = {public:?}\nphp = {{ socket = {socket:?} }}\n"
        );
        let other = "[[sites]]\nhost = 'blog'\nport = 1\n";
        let [with, without] = [&site, other].map(|text| Config::parse(text).unwrap());
        let count = |folders: &Folders| folders.of(&with.sites[0]).unwrap().ahead.clone().unwrap();
        let first = Folders::open(&with, &Folders::trusting(place.0.clone()));
        let answer = count(&first);
        let gone = Folders::open(&without, &first);
        drop(first);
        let back = Folders::open(&with, &Folders::open(&without, &gone));
        assert!(Arc::ptr_eq(&count(&back), &answer));
        drop((back, answer));
        assert!(Folders::open(&without, &gone).ahead.is_empty());
    }

    /// Both lie below the same link, and Pitu looks for one after the other.
    #[test]
    fn a_deploy_during_a_reload_never_mixes_two_releases() {
        let place = Place::new("during");
        for release in ["1", "2"] {
            place.write(&format!("{release}/index.php"), "");
            leave_socket(&place.0.join(release).join("s"));
        }
        let current = place.0.join("current");
        let point_to = |release: &str| {
            let _ = fs::remove_file(&current);
            symlink(release, &current).unwrap();
        };
        let text = format!(
            "[[sites]]\nhost = 'shop'\npublic = {current:?}\nphp = {{ socket = {:?} }}\n",
            current.join("s")
        );
        let config = Config::parse(&text).unwrap();
        let check = |folders: &Folders, release: &str| {
            let (folder, socket) = folders.of(&config.sites[0]).unwrap().program().unwrap();
            assert_eq!(folder.real(), place.0.join(release));
            assert_eq!(socket, place.0.join(release).join("s"));
        };
        point_to("1");
        let first = Folders::open(&config, &Folders::trusting(place.0.clone()));
        check(&first, "1");

        let next = Folders::open_while(&config, &first, || point_to("2"));
        check(&next, "2");
        assert!(next.problems().is_empty(), "{:?}", next.problems());

        // Without an end, the last pair stays.
        let mut releases = ["1", "2"].into_iter().cycle();
        let mut count = 0;
        let kept = Folders::open_while(&config, &first, || {
            count += 1;
            point_to(releases.next().unwrap());
        });
        assert_eq!(count, TRIES);
        check(&kept, "1");
        let [problem] = kept.problems() else {
            panic!("{:?}", kept.problems());
        };
        let words = "is not used: the way to it changed while Pitu looked. Reload again. The \
                     site keeps the last folder and socket that worked.";
        assert!(problem.to_string().ends_with(words), "{problem}");
    }

    /// There are only as many open files as two revisions need.
    #[cfg(target_os = "linux")]
    #[test]
    fn another_try_first_closes_the_folders_of_the_last_one() {
        let place = Place::new("tries");
        for release in ["1", "2"] {
            place.write(&format!("{release}/index.php"), "");
            leave_socket(&place.0.join(release).join("s"));
        }
        let mut text = String::new();
        for name in ["a", "b", "c"] {
            let public = place.folder(name);
            write!(
                text,
                "[[sites]]\nhost = '{name}'\npublic = {public:?}\nport = 1\n"
            )
            .unwrap();
        }
        let current = place.0.join("current");
        write!(
            text,
            "[[sites]]\nhost = 'shop'\npublic = {current:?}\nphp = {{ socket = {:?} }}\n",
            current.join("s")
        )
        .unwrap();
        let config = Config::parse(&text).unwrap();
        let open = || {
            let files = fs::read_dir("/proc/self/fd").unwrap();
            let links = files.filter_map(|file| fs::read_link(file.ok()?.path()).ok());
            links.filter(|link| link.starts_with(&place.0)).count()
        };
        let mut releases = ["1", "2"].into_iter().cycle();
        let mut counts = Vec::new();
        symlink("2", &current).unwrap();
        Folders::open_while(&config, &Folders::trusting(place.0.clone()), || {
            counts.push(open());
            fs::remove_file(&current).unwrap();
            symlink(releases.next().unwrap(), &current).unwrap();
        });
        assert_eq!(counts, [0; TRIES]);
    }

    #[test]
    fn a_kept_socket_ends_when_another_site_gets_it() {
        let place = Place::new("given");
        place.write("one/index.php", "");
        place.folder("empty");
        symlink("one", place.0.join("link")).unwrap();
        let [one, other] = ["one/sock", "other"].map(|name| place.0.join(name));
        let site = |host: &str, folder: &str, socket: &Path| {
            let folder = place.0.join(folder);
            format!(
                "[[sites]]\nhost = '{host}'\npublic = {folder:?}\nphp = {{ socket = {socket:?} }}\n"
            )
        };
        let open = |text: String, last: &Folders| {
            let config = Config::parse(&text).unwrap();
            let folders = Folders::open(&config, last);
            (config.sites, folders)
        };
        let trusting = Folders::trusting(place.0.clone());
        let (_, first) = open(site("shop", "one", &one), &trusting);
        // The same place has two names.
        let same = place.0.join("link/sock");
        for (next, is_given_away) in [
            (site("blog", "one", &other), false),
            (site("blog", "one", &same), true),
            // The folder of the new owner has no program either.
            (site("blog", "empty", &same), true),
        ] {
            let (sites, folders) = open(site("shop", "empty", &other) + &next, &first);
            let kept = folders.of(&sites[0]).unwrap().program();
            assert_eq!(kept.is_none(), is_given_away, "{next}");
            assert_eq!(folders.is_given_away(&one, &sites[0]), is_given_away);
        }
        // Two sites can have one PHP-FPM.
        let both = site("Shop", "one", &one) + &site("blog", "one", &same);
        let (sites, folders) = open(both, &first);
        for site in &sites {
            assert!(!folders.is_given_away(&one, site));
        }
    }

    #[test]
    fn a_program_and_its_socket_stay_together() {
        let place = Place::new("pairs");
        place.write("one/index.php", "");
        place.write("two/index.php", "");
        place.folder("empty");
        let config = |folder: &str, socket: Option<&str>| {
            let way = socket.map_or("port = 1".to_owned(), |socket| {
                format!("php = {{ socket = '{socket}' }}")
            });
            let folder = place.0.join(folder);
            let text = format!("[[sites]]\nhost = 'shop'\n{way}\npublic = {folder:?}\n");
            Config::parse(&text).unwrap()
        };
        let mut last = Folders::default();
        // Each configuration, and the pair and the last words of the problem after it.
        for (folder, socket, pair, words) in [
            (
                "empty",
                Some("/a"),
                None,
                "answers with 502 until a reload finds this solved.",
            ),
            ("one", None, None, ""),
            // The application had no program for PHP.
            (
                "empty",
                Some("/a"),
                None,
                "502 until a reload finds this solved.",
            ),
            ("one", Some("/a"), Some(("one", "/a")), ""),
            ("one", Some("/b"), Some(("one", "/b")), ""),
            (
                "empty",
                Some("/c"),
                Some(("one", "/b")),
                "last folder and socket that worked.",
            ),
            (
                "none",
                Some("/d"),
                Some(("one", "/b")),
                "last folder and socket that worked.",
            ),
            ("none", None, None, "The application gets these requests."),
            (
                "none",
                Some("/d"),
                None,
                "502 until a reload finds this solved.",
            ),
            ("two", Some("/d"), Some(("two", "/d")), ""),
        ] {
            let config = config(folder, socket);
            let next = Folders::open(&config, &last);
            let found = next.of(&config.sites[0]).and_then(OfSite::program);
            let found = found.map(|(folder, socket)| (folder.real().to_owned(), socket));
            let pair = pair.map(|(folder, socket)| (place.0.join(folder), Path::new(socket)));
            assert_eq!(found, pair, "{folder} {socket:?}");
            let problem = next.problems().first().map(ToString::to_string);
            assert!(
                problem.unwrap_or_default().ends_with(words),
                "{folder} {socket:?}"
            );
            assert_eq!(next.problems().is_empty(), words.is_empty());
            last = next;
        }
        // The path has to lead to the program, not only the open folder.
        let empty = config("empty", Some("/d"));
        fs::rename(place.0.join("two"), place.0.join("moved")).unwrap();
        let next = Folders::open(&empty, &last);
        assert!(next.of(&empty.sites[0]).unwrap().program().is_none());
        let moved = config("moved", Some("/d"));
        let next = Folders::open(&moved, &last);
        let (folder, _) = next.of(&moved.sites[0]).unwrap().program().unwrap();
        assert_eq!(folder.real(), place.0.join("moved"));
    }
}
