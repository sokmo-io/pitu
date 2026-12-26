//! The folders of the sites, and files in them.
//!
//! A folder is opened with the configuration and stays the same until the next reload, also
//! when a deploy moves the link that led to it. Every file is opened from there, one name
//! after the other and without following a link. So nothing that a site writes into its
//! folder leads out of it, not even while Pitu looks.
//!
//! Everything here can wait for the disk.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fmt::{self, Display, Formatter};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use rustix::fs::{AtFlags, Mode, OFlags, openat, statat};
use rustix::io::Errno;
use rustix::process::geteuid;

use super::answer::Facts;
use super::path::Wanted;
use crate::config::{Config, Site};

/// The administrator of the system.
const ROOT: u32 = 0;
/// So many links Linux follows in one path.
const MOST_LINKS: usize = 40;
/// These lie in the folder of an application, next to its public one.
const OF_APPLICATIONS: [&str; 2] = ["artisan", ".env"];

/// To look inside a folder, nobody has to be allowed to list it.
#[cfg(target_os = "linux")]
const FOLDER: OFlags = OFlags::PATH;
#[cfg(not(target_os = "linux"))]
const FOLDER: OFlags = OFlags::RDONLY;

/// Open a folder below another one, unless it is a link.
fn step(folder: impl AsFd, name: &[u8]) -> rustix::io::Result<OwnedFd> {
    let flags = FOLDER | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    openat(folder, name, flags, Mode::empty())
}

/// One open folder.
#[derive(Debug)]
pub struct Folder {
    handle: File,
    /// The device and the number of the folder on it.
    id: (u64, u64),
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
            id: (facts.dev(), facts.ino()),
        })
    }

    /// Open a file in this folder. There is none if one of the names is missing, is a link or
    /// is not what it has to be.
    ///
    /// # Errors
    ///
    /// Returns an error if there is something, and the system does not let Pitu read it.
    pub fn file(&self, wanted: &Wanted) -> io::Result<Option<(File, Facts)>> {
        match self.find(wanted) {
            Ok(file) => {
                // What was opened counts, because another file can take the name at any time.
                let metadata = file.metadata()?;
                Ok(metadata.is_file().then(|| (file, facts(&metadata))))
            }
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

    fn find(&self, wanted: &Wanted) -> rustix::io::Result<File> {
        let mut names = wanted.names().peekable();
        let mut last: Option<OwnedFd> = None;
        while let Some(name) = names.next() {
            let from = last.as_ref().map_or(self.handle.as_fd(), AsFd::as_fd);
            if names.peek().is_none() {
                // Without waiting for whoever writes to a pipe. A plain file does not mind.
                let flags = OFlags::RDONLY
                    | OFlags::NOFOLLOW
                    | OFlags::NONBLOCK
                    | OFlags::NOCTTY
                    | OFlags::CLOEXEC;
                return openat(from, name, flags, Mode::empty()).map(File::from);
            }
            last = Some(step(from, name)?);
        }
        Err(Errno::NOENT)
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
        let mut real = PathBuf::from("/");
        let mut owner = None;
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
            let metadata = fs::symlink_metadata(&real)?;
            let of = metadata.uid();
            if owner.is_none() && of != ROOT && of != own {
                owner = Some((real.clone(), of));
            }
            if !metadata.is_symlink() {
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

/// Why a folder cannot be used.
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
}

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

/// A folder of a site that Pitu does not use as the configuration says.
#[derive(Debug)]
pub struct Problem {
    site: String,
    key: &'static str,
    path: PathBuf,
    fault: Fault,
    keeps_last: bool,
}

/// A path as one line, whatever is in it. The user of a site can choose where a link points.
fn quoted(path: &Path) -> String {
    format!("{:?}", path.to_string_lossy())
}

impl Display for Problem {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let Self {
            site, key, path, ..
        } = self;
        let path = quoted(path);
        write!(f, "Site {site}: the {key} folder {path} is not used: ")?;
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
        }
        f.write_str(if self.keeps_last {
            ". The site keeps the last folder that worked."
        } else {
            ". The application gets these requests."
        })
    }
}

/// The open folders of one site.
#[derive(Debug, Clone)]
pub struct OfSite {
    public: Arc<Folder>,
    storage: Option<Arc<Folder>>,
}

impl OfSite {
    /// The folder in which a file has to be.
    pub fn holding(&self, wanted: &Wanted) -> Option<&Arc<Folder>> {
        if wanted.in_storage {
            self.storage.as_ref()
        } else {
            Some(&self.public)
        }
    }
}

/// The open folders of all sites of one configuration.
#[derive(Debug, Default)]
pub struct Folders {
    /// By the `id` of the site.
    sites: HashMap<String, OfSite>,
    problems: Vec<Problem>,
}

impl Folders {
    /// Open the folders of a configuration. A site whose folder cannot be used keeps the one
    /// in `last`, if there is one, and the other sites do not notice.
    pub fn open(config: &Config, last: &Self) -> Self {
        let mut folders = Self::default();
        for site in &config.sites {
            let Some(path) = &site.public else { continue };
            let before = last.of(site);
            let id = site.id();
            let public = before.map(|before| &before.public);
            let Some(public) = folders.one(&id, "public", path, public) else {
                continue;
            };
            let storage = site.storage.as_ref().and_then(|path| {
                let storage = before.and_then(|before| before.storage.as_ref());
                folders.one(&id, "storage", path, storage)
            });
            let of_site = OfSite { public, storage };
            folders.sites.insert(id.into_owned(), of_site);
        }
        folders
    }

    fn one(
        &mut self,
        id: &str,
        key: &'static str,
        path: &Path,
        last: Option<&Arc<Folder>>,
    ) -> Option<Arc<Folder>> {
        match Folder::open(path) {
            // The same one is open only once, however many revisions have it.
            Ok(folder) => match last.filter(|last| last.id == folder.id) {
                Some(last) => Some(Arc::clone(last)),
                None => Some(Arc::new(folder)),
            },
            Err(fault) => {
                self.problems.push(Problem {
                    site: id.to_owned(),
                    key,
                    path: path.to_owned(),
                    fault,
                    keeps_last: last.is_some(),
                });
                last.cloned()
            }
        }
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
    use std::os::unix::fs::{PermissionsExt, symlink};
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
                            keeps the last folder that worked.";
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
            key: "public",
            path: "/home/deploy/shop/current/public".into(),
            fault: Fault::OtherOwner {
                real: "/home/deploy/shop/releases/7/public".into(),
                last: ROOT,
                place: "/home/deploy".into(),
                owner: 1001,
            },
            keeps_last: false,
        };
        let guide = include_str!("../../../../docs/guides/files.md");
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
            key: "public",
            path: "/srv/shop/public".into(),
            fault,
            keeps_last: false,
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
}
