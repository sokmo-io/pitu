//! The configuration in use, and how a new revision replaces it.

mod changes;

use changes::Changes;
pub use changes::{ConfigFile, ConfigStatus};

use std::collections::HashMap;
use std::mem;
use std::net::SocketAddr;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::sync::futures::Notified;

use crate::acme::Challenges;
use crate::certificates::{Folder, Problem};
use crate::config::{Config, ConfigError, LoadError, Server};
use crate::files::folder::Folders;
use crate::maintenance::Pages;
use crate::metrics::{CertificateMetrics, Counts, Dates, Index, SiteMetrics};
use crate::routing::Router;
use crate::tls::Certificates;

/// The routes of one configuration, and the certificates and folders that were
/// opened with it.
#[derive(Debug)]
pub struct Revision {
    router: Arc<Router<'static>>,
    certificates: Certificates,
    folders: Arc<Folders>,
    pub(crate) pages: Arc<Pages>,
    told: Told,
}

/// What the log remembers about each site, by its `id`.
///
/// A site keeps its mark over a reload, and one that is gone takes it away. A request that
/// still has an older revision changes the same marks, and brings none back.
#[derive(Debug, Default)]
struct Told(HashMap<Box<str>, Notices>);

#[derive(Debug)]
struct Notices {
    exposed: Arc<AtomicBool>,
    port: Option<u16>,
    failed: Arc<AtomicBool>,
    paths: HashMap<u16, Arc<AtomicBool>>,
}

impl Notices {
    fn failure(&self, port: u16) -> Option<&Arc<AtomicBool>> {
        if self.port == Some(port) {
            Some(&self.failed)
        } else {
            self.paths.get(&port)
        }
    }
}

impl Told {
    fn of(config: &Config, last: &Self) -> Self {
        let marks = config.sites.iter().map(|site| {
            let id = site.id();
            let before = last.0.get(&*id);
            let kept = |port| {
                before
                    .and_then(|old| old.failure(port))
                    .cloned()
                    .unwrap_or_default()
            };
            let mut paths = HashMap::new();
            for port in site.ports().filter(|&port| Some(port) != site.port) {
                paths.entry(port).or_insert_with(|| kept(port));
            }
            let notices = Notices {
                exposed: before
                    .map(|old| Arc::clone(&old.exposed))
                    .unwrap_or_default(),
                port: site.port,
                failed: site.port.map(kept).unwrap_or_default(),
                paths,
            };
            (id.into(), notices)
        });
        Self(marks.collect())
    }
}

impl Revision {
    /// The site must still own the port. A reload can give it to another site.
    pub(crate) fn has_port(&self, id: &str, port: u16) -> bool {
        self.told
            .0
            .get(id)
            .is_some_and(|site| site.failure(port).is_some())
    }

    /// Say something about a site that is worth a single line. `say` returns whether it
    /// worked, or else the next one tries again.
    pub(crate) fn tell_once(&self, id: &str, say: impl FnOnce() -> bool) {
        let Some(site) = self.told.0.get(id) else {
            return;
        };
        let is_told = &site.exposed;
        // Most of the time, nobody has to write here.
        if is_told.load(Ordering::Acquire) || is_told.swap(true, Ordering::AcqRel) {
            return;
        }
        if !say() {
            is_told.store(false, Ordering::Release);
        }
    }

    /// The certificates for new connections.
    pub fn certificates(&self) -> &Certificates {
        &self.certificates
    }

    /// Pages that could not be loaded at startup. Their sites serve the short text.
    pub fn page_problems(&self) -> &[ConfigError] {
        &self.pages.problems
    }

    /// The folders with the files of the sites, and what is wrong with them.
    pub fn folders(&self) -> &Folders {
        &self.folders
    }
}

impl Deref for Revision {
    type Target = Router<'static>;

    fn deref(&self) -> &Self::Target {
        &self.router
    }
}

/// What the operator should know about a reload that worked.
#[derive(Debug, Default)]
pub struct Reloaded {
    /// The number of connections, if the default had to be lowered.
    pub lowered: Option<u32>,
    /// Certificate problems, including files that need renewal.
    pub problems: Vec<Problem>,
}

/// The limits on time that a connection needs between its requests. There it reads them
/// without the lock of a [`View`].
///
/// A reload changes them one after the other, a moment before the [`Revision`]. Whoever
/// reads in that moment gets an old or a new limit, and each of them is valid.
#[derive(Debug, Default)]
struct Times {
    header_seconds: AtomicU32,
    idle_seconds: AtomicU32,
}

impl Times {
    fn set(&self, server: &Server) {
        let Self {
            header_seconds,
            idle_seconds,
        } = self;
        header_seconds.store(server.header_seconds, Ordering::Release);
        idle_seconds.store(server.idle_seconds, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
struct Published {
    revision: Arc<Revision>,
    index: Option<Arc<Index>>,
}

/// The current revision, shared by every connection.
///
/// A revision is built completely before it is published in one step. Only two limits
/// on time have a place of their own, see `Times`. A failed reload changes nothing.
#[derive(Debug)]
pub struct Live {
    current: RwLock<Published>,
    pub(crate) counts: Option<Counts>,
    /// Lets a complete answer skip the log and the configuration while all is well.
    failed: AtomicUsize,
    changes: Mutex<Option<Changes>>,
    /// Absent for a server without HTTPS.
    folder: Option<Folder>,
    times: Times,
    /// Changes after `current` does.
    version: AtomicU32,
    /// Held for all of a reload, which can hang for as long as the disk with a folder does.
    reloading: Mutex<()>,
    /// Held while a revision is put together from the last one. Only the certificates are read
    /// meanwhile, so whoever has a new one never waits for a folder.
    publishing: Mutex<()>,
    /// What each core has seen last.
    views: Mutex<Vec<Weak<Seen>>>,
    /// Tells the part that gets certificates about a new configuration.
    reloaded: Notify,
    /// Tells every request in a queue about a new revision.
    published: Notify,
    challenges: Challenges,
    open_files: u64,
    cores: usize,
    /// Where this server listens, if it said so.
    open: Option<Vec<SocketAddr>>,
}

impl Live {
    /// Start with a first revision, without HTTPS.
    ///
    /// # Errors
    ///
    /// Returns the validation error if the configuration is invalid.
    pub fn new(config: Config) -> Result<Self, ConfigError> {
        Ok(Self::start(
            Router::owned(config)?,
            Certificates::default(),
            None,
        ))
    }

    /// Start with a first revision, and read the certificates in a folder now
    /// and with every reload.
    ///
    /// The second value lists certificate problems, including files that need renewal.
    ///
    /// # Errors
    ///
    /// Returns the validation error if the configuration is invalid.
    pub fn with_certificates(
        config: Config,
        folder: Folder,
    ) -> Result<(Self, Vec<Problem>), ConfigError> {
        let router = Router::owned(config)?;
        let (certificates, problems) = folder.load(router.config(), &Certificates::default());
        Ok((Self::start(router, certificates, Some(folder)), problems))
    }

    fn start(router: Router<'static>, certificates: Certificates, folder: Option<Folder>) -> Self {
        let pages = Arc::new(Pages::load(router.config()));
        let times = Times::default();
        times.set(router.server());
        let folders = Folders::open(router.config(), &Folders::default());
        let revision = Revision {
            told: Told::of(router.config(), &Told::default()),
            router: Arc::new(router),
            certificates,
            folders: Arc::new(folders),
            pages,
        };
        Self {
            counts: None,
            times,
            current: RwLock::new(Published {
                revision: Arc::new(revision),
                index: None,
            }),
            failed: AtomicUsize::new(0),
            changes: Mutex::default(),
            folder,
            version: AtomicU32::new(0),
            reloading: Mutex::new(()),
            publishing: Mutex::new(()),
            views: Mutex::default(),
            reloaded: Notify::new(),
            published: Notify::new(),
            challenges: Challenges::default(),
            open_files: u64::MAX,
            cores: 1,
            open: None,
        }
    }

    /// Check later revisions against the number of files that may be open, for
    /// a server on this number of cores.
    #[must_use]
    pub fn with_open_files(mut self, open_files: u64, cores: usize) -> Self {
        self.open_files = open_files;
        self.cores = cores;
        self
    }

    /// Check later revisions against the addresses that are really open. They can come
    /// from an option, and the system can have chosen the port.
    #[must_use]
    pub fn with_open_addresses(mut self, open: Vec<SocketAddr>) -> Self {
        self.open = Some(open);
        self
    }

    /// Take the folders down to `above` as they are on the way to a socket, so that a test can
    /// have its sockets in a folder for temporary files. This is not a setting.
    #[doc(hidden)]
    #[must_use]
    pub fn trusting(mut self, above: PathBuf) -> Self {
        let current = self.current.get_mut();
        let current = current.unwrap_or_else(PoisonError::into_inner);
        let current = &mut current.revision;
        let folders = Folders::open(current.config(), &Folders::trusting(above));
        *current = Arc::new(Revision {
            router: Arc::clone(&current.router),
            pages: Arc::clone(&current.pages),
            certificates: current.certificates.clone(),
            folders: Arc::new(folders),
            told: Told::of(current.config(), &current.told),
        });
        self
    }

    /// Enable per-worker counters for tests and benchmarks only.
    #[doc(hidden)]
    #[must_use]
    pub fn with_metrics(mut self, workers: usize) -> Self {
        let current = self
            .current
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        self.counts = Some(Counts::default());
        current.index = Some(Arc::new(Index::new(
            current.revision.config(),
            current.revision.certificates(),
            workers,
        )));
        self
    }

    /// A snapshot for tests and benchmarks. Retired sites are absent.
    #[doc(hidden)]
    pub fn metrics(&self, id: &str) -> Option<SiteMetrics> {
        let current = self.current.read().unwrap_or_else(PoisonError::into_inner);
        current.index.as_ref()?.total(id)
    }

    /// Take the dates with the revision that determines which orders to start.
    pub(crate) fn for_orders(&self) -> (Arc<Revision>, Option<Arc<Dates>>) {
        let current = self.current.read().unwrap_or_else(PoisonError::into_inner);
        let dates = current.index.as_ref().map(|index| Arc::clone(&index.dates));
        (Arc::clone(&current.revision), dates)
    }

    /// Test the certificates still offered at this Unix second.
    #[doc(hidden)]
    pub fn certificate_metrics(&self, id: &str, now: u64) -> Option<CertificateMetrics> {
        self.for_orders().1?.snapshot(id, now)
    }

    /// The current revision. Keep the result for the whole request, so that a
    /// reload cannot change its site halfway.
    pub fn current(&self) -> Arc<Revision> {
        Arc::clone(
            &self
                .current
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .revision,
        )
    }

    fn awaits_answer(&self) -> bool {
        self.failed.load(Ordering::Acquire) != 0
    }

    /// The log lock keeps the mark and the entry together. Hold the revision too, so
    /// that a reload cannot count the old marks and then publish the new ones.
    pub(crate) fn set_failed_if(
        &self,
        id: &str,
        port: u16,
        failed: bool,
        keep: impl FnOnce() -> bool,
    ) {
        let current = self.current.read().unwrap_or_else(PoisonError::into_inner);
        let Some(mark) = current
            .revision
            .told
            .0
            .get(id)
            .and_then(|site| site.failure(port))
        else {
            return;
        };
        if mark.load(Ordering::Relaxed) == failed || !keep() {
            return;
        }
        if mark.swap(failed, Ordering::Relaxed) == failed {
            return;
        }
        if failed {
            self.failed.fetch_add(1, Ordering::Release);
        } else {
            self.failed.fetch_sub(1, Ordering::Release);
        }
    }

    /// The time for a head that begins now.
    pub(crate) fn head_time(&self) -> Duration {
        Duration::from_secs(self.times.header_seconds.load(Ordering::Acquire).into())
    }

    /// How long a connection may be open without a request from now on.
    pub(crate) fn idle_time(&self) -> Duration {
        Duration::from_secs(self.times.idle_seconds.load(Ordering::Acquire).into())
    }

    /// Replace the configuration with the content of a file, and read the
    /// certificates and open the folders again. One that cannot be used is no
    /// error. Its site keeps the last one.
    ///
    /// # Errors
    ///
    /// Returns an error and keeps the current revision if the file cannot be
    /// read, is invalid, changes an address, needs too many open files or
    /// names a maintenance page that cannot be loaded, unless its site was missing
    /// the same page before.
    pub fn reload(&self, path: &Path) -> Result<Reloaded, LoadError> {
        self.reload_with(path, Folders::open)
    }

    fn reload_with(
        &self,
        path: &Path,
        open: impl FnOnce(&Config, &Folders) -> Folders,
    ) -> Result<Reloaded, LoadError> {
        // Without this, a slow reload could publish an older file last.
        let _reloading = lock(&self.reloading);
        let invalid = |error| LoadError::config(path, error);
        let (mut config, file) = ConfigFile::load(path, self.open.as_deref())?;
        let current = self.current();
        current.config().check_reload(&config).map_err(invalid)?;
        let lowered = config
            .fit_open_files(self.open_files, self.cores)
            .map_err(invalid)?;
        // Only a reload changes these, so they are still the last ones afterwards.
        let pages = Pages::load(&config).require_new(&config, current.config(), &current.pages);
        let pages = Arc::new(pages.map_err(invalid)?);
        let folders = open(&config, &current.folders);
        folders.use_ports(&mut config);
        let router = Router::replacing(config, &current).map_err(invalid)?;
        let _publishing = lock(&self.publishing);
        // There can be a new certificate since then.
        let current = self.current();
        let (certificates, problems) = match &self.folder {
            Some(folder) => folder.load(router.config(), &current.certificates),
            None => Default::default(),
        };
        let mut changes = lock(&self.changes);
        self.publish(Arc::new(router), certificates, Arc::new(folders), pages);
        *changes = Some(Changes::new(file));
        self.reloaded.notify_one();
        Ok(Reloaded { lowered, problems })
    }

    /// Put a new certificate of one site in place and use it. `now` is the time by which
    /// it was checked.
    ///
    /// No reload ends while `place` runs, so it sees the configuration that is in use
    /// afterwards. If it returns `false`, nothing changes and there is no result.
    pub(crate) fn replace<E>(
        &self,
        id: &str,
        now: u64,
        place: impl FnOnce() -> Result<bool, E>,
    ) -> Result<Option<Vec<Problem>>, E> {
        let _publishing = lock(&self.publishing);
        if !place()? {
            return Ok(None);
        }
        let Some(folder) = &self.folder else {
            return Ok(Some(Vec::new()));
        };
        let current = self.current();
        let last = &current.certificates;
        let (certificates, problems) = folder.refresh(current.config(), last, id, now);
        let folders = Arc::clone(&current.folders);
        self.publish(
            Arc::clone(&current.router),
            certificates,
            folders,
            Arc::clone(&current.pages),
        );
        Ok(Some(problems))
    }

    /// Only for the holder of the `publishing` lock.
    fn publish(
        &self,
        router: Arc<Router<'static>>,
        certificates: Certificates,
        folders: Arc<Folders>,
        pages: Arc<Pages>,
    ) {
        self.times.set(router.server());
        let used = Arc::clone(&folders);
        let last = self
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let index = last
            .index
            .as_ref()
            .map(|old| Arc::new(old.next(router.config(), &certificates)));
        let revision = Arc::new(Revision {
            told: Told::of(router.config(), &last.revision.told),
            router,
            certificates,
            pages,
            folders,
        });
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        if self.awaits_answer() {
            let sites = revision.told.0.values();
            let failed = sites
                .flat_map(|site| std::iter::once(&site.failed).chain(site.paths.values()))
                .filter(|mark| mark.load(Ordering::Relaxed))
                .count();
            self.failed.store(failed, Ordering::Release);
        }
        *current = Published { revision, index };
        drop(current);
        drop(last);
        self.version.fetch_add(1, Ordering::Release);
        used.use_numbers();
        drop(used);
        self.published.notify_waiters();
        // A core without a request would keep the old folders open.
        lock(&self.views).retain(|seen| {
            let seen = seen.upgrade();
            seen.inspect(|seen| refreshed(seen, self, |_| ())).is_some()
        });
    }

    /// Whether the certificate of a site is not for Pitu to get, because the
    /// operator provides it or there is no HTTPS.
    pub(crate) fn provides(&self, id: &str) -> bool {
        self.folder
            .as_ref()
            .is_none_or(|folder| folder.provides(id))
    }

    /// Wait for the next revision after this call.
    pub(crate) fn published(&self) -> Notified<'_> {
        self.published.notified()
    }

    /// Wait for the next configuration.
    pub(crate) async fn reloaded(&self) {
        self.reloaded.notified().await;
    }

    /// The answers for issuers that check a name.
    pub fn challenges(&self) -> &Challenges {
        &self.challenges
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A revision with a second count, for the requests of one core only. Cores that
/// change the same count slow each other down.
pub(crate) type Held = Arc<Arc<Revision>>;
/// The same for the routes alone, which keep no folder open.
type Routes = Arc<Arc<Router<'static>>>;

/// A version and its revision. Its core takes the lock, and a reload for a moment, so nobody
/// waits for long.
type Seen = Mutex<Cached>;

#[derive(Debug)]
struct Cached {
    version: u32,
    revision: Held,
    routes: Routes,
    index: Option<Arc<Index>>,
}

/// Most readers only need the revision. Only a request takes both together.
fn refreshed<T>(seen: &Seen, live: &Live, read: impl FnOnce(&Cached) -> T) -> T {
    let mut seen = lock(seen);
    if seen.version == live.version.load(Ordering::Acquire) {
        return read(&seen);
    }
    let last = mem::replace(&mut *seen, View::read(live));
    let current = read(&seen);
    drop(seen);
    // The last one of these closes its folders, so nobody waits for that.
    drop(last);
    current
}

/// The current revision as one core reads it.
///
/// Cores that change one shared count with every request slow each other down.
/// With a view they share only a version, which they read. A view counts the routes on their own,
/// so a request that waits can let go of the revision and its folders.
#[derive(Debug)]
pub struct View {
    live: Arc<Live>,
    seen: Arc<Seen>,
}

impl View {
    /// A view for one core.
    pub fn new(live: Arc<Live>) -> Self {
        let mut views = lock(&live.views);
        let seen = Arc::new(Mutex::new(Self::read(&live)));
        views.push(Arc::downgrade(&seen));
        drop(views);
        Self { live, seen }
    }

    /// The version comes first. An older revision never passes for a newer one,
    /// and a reload in between only means that the next request reads again.
    fn read(live: &Live) -> Cached {
        let version = live.version.load(Ordering::Acquire);
        let current = live.current.read().unwrap_or_else(PoisonError::into_inner);
        Cached {
            version,
            revision: Arc::new(Arc::clone(&current.revision)),
            routes: Arc::new(Arc::clone(&current.revision.router)),
            index: current.index.clone(),
        }
    }

    /// What this is a view of.
    pub fn live(&self) -> &Live {
        &self.live
    }

    /// Another number after each change of the revision, and 0 before the first one. Whoever
    /// reads it first gets that revision or a later one.
    pub(crate) fn version(&self) -> u32 {
        self.live.version.load(Ordering::Acquire)
    }

    /// One stopped application must not send the answers of every site to the log lock.
    pub(crate) fn awaits_answer(&self, id: &str, port: u16) -> bool {
        self.live.awaits_answer()
            && self
                .current()
                .told
                .0
                .get(id)
                .and_then(|site| site.failure(port))
                .is_some_and(|mark| mark.load(Ordering::Relaxed))
    }

    /// The same as [`Live::current`]. A finished reload is always seen.
    pub fn current(&self) -> Held {
        refreshed(&self.seen, &self.live, |seen| Arc::clone(&seen.revision))
    }

    pub(crate) fn for_request(&self) -> (Held, Routes, Option<Arc<Index>>) {
        refreshed(&self.seen, &self.live, |seen| {
            let routes = Arc::clone(&seen.routes);
            (Arc::clone(&seen.revision), routes, seen.index.clone())
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::mpsc::channel;
    use std::thread;

    use super::*;

    fn file(name: &str, text: &str) -> PathBuf {
        let name = format!("pitu-live-{name}-{}.toml", std::process::id());
        let file = std::env::temp_dir().join(name);
        fs::write(&file, text).unwrap();
        file
    }

    #[test]
    fn path_ports_belong_to_the_site_until_a_reload_gives_them_away() {
        let text = |port| {
            format!(
                "[[sites]]\nhost = 'example.com'\nport = 8001\n\
            [[sites.paths]]\nprefix = '/a'\nport = {port}\n\
            [[sites.paths]]\nexact = '/b'\nport = {port}\n"
            )
        };
        let live = Live::new(Config::parse(&text(8002)).unwrap()).unwrap();
        let old = live.current();
        let id = "example.com";
        assert!(old.has_port(id, 8002));
        assert!(old.folders().has_port(&old.config().sites[0], Some(8002)));
        live.set_failed_if(id, 8002, true, || true);
        live.set_failed_if(id, 8001, false, || true);
        assert!(live.awaits_answer());
        let path = file("paths", &text(8002));
        live.reload(&path).unwrap();
        live.set_failed_if(id, 8002, false, || true);
        assert!(!live.awaits_answer());
        live.set_failed_if(id, 8002, true, || true);
        fs::write(&path, text(443)).unwrap();
        assert!(live.reload(&path).is_err());
        assert!(live.current().has_port(id, 8002));
        fs::write(&path, text(8003)).unwrap();
        live.reload(&path).unwrap();
        assert!(!live.awaits_answer());
        assert!(old.has_port(id, 8002));
        assert!(!live.current().has_port(id, 8002));
        assert!(live.current().has_port(id, 8003));
        fs::remove_file(path).unwrap();
    }

    /// The part of Pitu that gets certificates has one thread. While that waited for the
    /// folder, Pitu could not stop.
    #[test]
    fn a_certificate_is_put_in_place_while_a_folder_hangs() {
        let text = |port| format!("[[sites]]\nhost = 'example.com'\nport = {port}\n");
        let live = Arc::new(Live::new(Config::parse(&text(1)).unwrap()).unwrap());
        let path = file("hangs", &text(2));
        let (hangs, began) = channel();
        let (disk, answers) = channel::<()>();
        let (slow, config) = (Arc::clone(&live), path.clone());
        let reload = thread::spawn(move || {
            let open = |config: &Config, last: &Folders| {
                hangs.send(()).unwrap();
                answers.recv().unwrap();
                Folders::open(config, last)
            };
            slow.reload_with(&config, open).unwrap();
        });
        let wait = Duration::from_secs(20);
        began.recv_timeout(wait).unwrap();
        let (done, result) = channel();
        let renewing = Arc::clone(&live);
        thread::spawn(move || {
            let placed = renewing.replace("example.com", 0, || Ok::<_, ()>(true));
            done.send(placed.unwrap().is_some()).unwrap();
        });
        assert_eq!(result.recv_timeout(wait), Ok(true), "it waits for the disk");
        let port = || live.current().config().sites[0].port.unwrap();
        assert_eq!(port(), 1);
        disk.send(()).unwrap();
        reload.join().unwrap();
        assert_eq!(port(), 2);
        fs::remove_file(path).unwrap();
    }

    /// Something can hold up a reload after it looked at the folders.
    #[tokio::test]
    async fn a_new_number_of_processes_counts_when_the_reload_does() {
        let name = format!("pitu-live-number-{}", std::process::id());
        let place = std::env::temp_dir().canonicalize().unwrap().join(name);
        fs::create_dir_all(&place).unwrap();
        fs::write(place.join("index.php"), "").unwrap();
        let text = |processes| {
            let socket = place.join("s");
            format!(
                "[[sites]]\nhost = 'example.com'\npublic = {place:?}\n\
                 php = {{ socket = {socket:?}, processes = {processes} }}\n"
            )
        };
        let live = Live::new(Config::parse(&text(1)).unwrap()).unwrap();
        let live = live.trusting(place.clone());
        let current = live.current();
        let of_site = current.folders().of(&current.config().sites[0]).unwrap();
        let turns = Arc::clone(of_site.turns().unwrap());
        let (who, wait) = ([192, 0, 2, 1].into(), Duration::from_secs(20));
        let first = turns.wait(who, false, wait).await;
        let other = Arc::clone(&turns);
        let second = tokio::spawn(async move { other.wait(who, false, wait).await });
        while turns.count() != (1, 1) {
            tokio::task::yield_now().await;
        }
        let path = file("number", &text(2));
        let open = |config: &Config, last: &Folders| {
            let next = Folders::open(config, last);
            assert_eq!(
                turns.count(),
                (1, 1),
                "the last configuration is still in use"
            );
            next
        };
        live.reload_with(&path, open).unwrap();
        assert_eq!(turns.count(), (2, 0));
        assert!(second.await.unwrap().is_some());
        drop(first);
        fs::remove_file(path).unwrap();
        fs::remove_dir_all(place).unwrap();
    }

    #[test]
    fn a_core_without_a_request_keeps_no_old_folder_open() {
        let text = "[[sites]]\nhost = 'example.com'\nport = 1\n";
        let live = Arc::new(Live::new(Config::parse(text).unwrap()).unwrap());
        let views = [(); 3].map(|()| View::new(Arc::clone(&live)));
        let path = file("cores", text);
        for _ in 0..2 {
            let last = Arc::downgrade(&live.current().folders);
            // Only one of them has something to do.
            drop(views[0].current());
            live.reload(&path).unwrap();
            assert!(last.upgrade().is_none());
        }
        for view in &views {
            assert!(Arc::ptr_eq(&*view.current(), &live.current()));
        }
        drop(views);
        live.reload(&path).unwrap();
        assert!(lock(&live.views).is_empty());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_site_hears_something_once_for_as_long_as_it_exists() {
        let file = std::env::temp_dir().join(format!("pitu-told-{}.toml", std::process::id()));
        let text = |sites: &[&str]| {
            let sites = sites.iter().enumerate();
            let sites = sites.map(|(at, id)| {
                format!(
                    "[[sites]]\nid = '{id}'\nhost = '{id}{at}.example'\nport = {}\n",
                    at + 1
                )
            });
            sites.collect::<String>()
        };
        let live = Live::new(Config::parse(&text(&["shop"])).unwrap()).unwrap();
        let reload = |sites: &[&str]| {
            fs::write(&file, text(sites)).unwrap();
            live.reload(&file).unwrap();
            live.current()
        };
        let says = |revision: &Revision, id: &str, works: bool| {
            let mut is_said = false;
            revision.tell_once(id, || {
                is_said = true;
                works
            });
            is_said
        };
        let first = live.current();
        assert!(says(&first, "shop", false));
        assert!(says(&first, "shop", true), "it did not work before");
        assert!(!says(&first, "shop", true));
        // The same site with another name beside a new one.
        let second = reload(&["preview", "shop"]);
        assert!(!says(&second, "shop", true));
        assert!(says(&second, "preview", true));
        for number in 0..20 {
            let id = format!("preview-{number}");
            let next = reload(&["shop", &id]);
            assert!(says(&next, &id, true));
            assert_eq!(next.told.0.len(), 2);
        }
        // A request that began before does not bring a site back.
        let last = reload(&["shop"]);
        assert!(!says(&second, "preview", true));
        assert_eq!(last.told.0.len(), 1);
        assert!(!says(&last, "preview", true), "nobody has it now");
        assert!(
            says(&reload(&["preview"]), "preview", true),
            "it is a new one"
        );
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn no_reload_ends_while_a_certificate_is_put_in_place() {
        let text = |port| format!("[[sites]]\nhost = 'example.com'\nport = {port}\n");
        let live = Live::new(Config::parse(&text(1)).unwrap()).unwrap();
        let file = std::env::temp_dir().join(format!("pitu-live-{}.toml", std::process::id()));
        fs::write(&file, text(2)).unwrap();
        let port = || live.current().config().sites[0].port.unwrap();
        thread::scope(|scope| {
            let placed = live.replace("example.com", 0, || {
                scope.spawn(|| live.reload(&file).unwrap());
                // Much longer than a reload takes.
                thread::sleep(Duration::from_millis(300));
                assert_eq!(port(), 1);
                Ok::<_, ()>(false)
            });
            assert!(placed.unwrap().is_none());
        });
        assert_eq!(port(), 2);
        fs::remove_file(file).unwrap();
    }
}
