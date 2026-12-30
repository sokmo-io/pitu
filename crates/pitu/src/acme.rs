//! Certificates from an issuer that speaks ACME, RFC 8555.
//!
//! [`Manager`] runs on a thread of its own, away from the threads that serve
//! requests. It decides which sites need a certificate, gets it with the
//! HTTP-01 challenge, saves it and publishes it through [`Live`]. The only parts
//! that a request can meet are [`Challenges`] and the certificates of the
//! current revision.
//!
//! What it knows is on disk before it acts on it. After a restart it goes on
//! with an open order instead of paying for a new one.

mod challenges;
mod client;
mod encoding;
mod http;
mod order;
mod schedule;
pub(crate) mod status;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::runtime;
use tokio::sync::Notify;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};
use tokio::time::sleep;

pub use self::challenges::{Challenges, Waiting};
use self::client::Failure;
pub(crate) use self::encoding::base64url;
use self::http::Http;
use self::order::{Job, LONGEST_HOLD, Outcome};
use self::schedule::{HOUR, Life, MINUTE};
use self::status::Status;
use self::store::{State, Store};
pub(crate) use self::store::{certificate as certificate_file, earlier as earlier_file};
use crate::config::{Acme, Site};
use crate::live::{Live, Revision};
use crate::metrics::{Dates, LastFailure};
use crate::x509::Facts;

/// How many sites may talk to the issuer at once.
const AT_ONCE: usize = 4;
/// Pitu looks at the clock this often, because the system can change it.
const LONGEST_WAIT: u64 = MINUTE;
/// A reload tries failed sites again, unless the last attempt was this recent.
/// The operator may have fixed the reason.
const RELOAD_PAUSE: u64 = 15 * MINUTE;

/// The time. Tests can move it forward.
#[derive(Debug, Default)]
pub struct Clock {
    ahead: AtomicU64,
    moved: Notify,
}

impl Clock {
    /// Seconds since 1970.
    pub fn now(&self) -> u64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        now.unwrap_or_default().as_secs() + self.ahead.load(Ordering::Relaxed)
    }

    /// Pretend that this much time has passed.
    pub fn forward(&self, time: Duration) {
        self.ahead.fetch_add(time.as_secs(), Ordering::Relaxed);
        self.moved.notify_one();
    }
}

/// What the orders of all sites share.
struct Shared {
    live: Arc<Live>,
    clock: Arc<Clock>,
    report: Box<dyn Fn(&str) + Send + Sync>,
    /// Held while an account is made, so that there is only one.
    registering: tokio::sync::Mutex<()>,
    /// The issuer is busy. No site asks it before this time.
    hold_until: AtomicU64,
}

/// Gets and renews certificates until it is dropped.
///
/// It does nothing while the configuration has no `[acme]` table.
#[derive(Debug)]
pub struct Manager {
    stop: Arc<Notify>,
    thread: Option<JoinHandle<()>>,
}

impl Manager {
    /// Start the thread. `report` gets one line for every certificate and every
    /// failure.
    ///
    /// # Errors
    ///
    /// Returns an error if the system cannot start a thread.
    pub fn start(
        live: Arc<Live>,
        clock: Arc<Clock>,
        report: impl Fn(&str) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let stop = Arc::new(Notify::new());
        let stopped = Arc::clone(&stop);
        let shared = Arc::new(Shared {
            live,
            clock,
            report: Box::new(report),
            registering: tokio::sync::Mutex::default(),
            hold_until: AtomicU64::new(0),
        });
        let thread = thread::Builder::new().name("pitu-acme".into());
        let thread = thread.spawn(move || {
            runtime.block_on(async {
                tokio::select! {
                    () = Rounds::new(shared).run() => {}
                    () = stopped.notified() => {}
                }
            });
            // A lookup of a name can still hang. Nobody needs its answer.
            runtime.shutdown_background();
        })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Manager {
    /// Orders stop where they are. The next start continues them.
    fn drop(&mut self) {
        self.stop.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The names of a site that an issuer can check, in a fixed order. Others, such
/// as `localhost`, get no certificate.
pub(crate) fn wanted(site: &Site) -> Vec<String> {
    let names = site.names().filter(|name| name.contains('.'));
    let mut names: Vec<_> = names.map(str::to_ascii_lowercase).collect();
    names.sort();
    names
}

/// Whether the configuration still wants a certificate for this site from the same issuer,
/// in the same place. Names that changed do not count, because a certificate for the
/// earlier ones is better than none.
fn is_wanted(live: &Live, acme: &Acme, id: &str) -> bool {
    wanted_site(&live.current(), live, acme, id).is_some()
}

/// The site, if [`is_wanted`].
fn wanted_site<'a>(revision: &'a Revision, live: &Live, acme: &Acme, id: &str) -> Option<&'a Site> {
    let config = revision.config();
    let now = config.acme.as_ref()?;
    let is_same = now.directory == acme.directory && now.storage == acme.storage;
    let mut sites = config.sites.iter().filter(|site| site.id() == id);
    sites.find(|site| is_same && !wanted(site).is_empty() && !live.provides(id))
}

/// A random part of a pause.
fn share() -> u16 {
    let mut bytes = [0; 2];
    // Without random numbers there is no TLS either. Any share is correct.
    let _ = aws_lc_rs::rand::fill(&mut bytes);
    u16::from_ne_bytes(bytes)
}

/// The certificate that a site uses now.
#[derive(Debug, Clone)]
struct Current {
    life: Life,
    renewal_id: Option<String>,
    /// Which of the wanted names it covers.
    names: Vec<String>,
    /// Which others an earlier certificate still serves.
    earlier: Vec<String>,
    /// The lives of all these certificates.
    lives: Vec<Life>,
}

impl Current {
    fn of(revision: &Revision, id: &str, wanted: &[String]) -> Option<Self> {
        let certificate = revision.certificates().of_site(id)?;
        let facts = Facts::read(certificate.key().cert.first()?)?;
        // One that took over from another ends at its time, and serves no name after that.
        let has_ended = certificate.has_ended();
        let covered = |name: &&String| !has_ended && certificate.names().allow(name);
        let served = |name: &&String| revision.certificates().find(name).is_some();
        let others = wanted.iter().filter(|name| !covered(name));
        let earlier = revision.certificates().earlier(id).iter();
        let in_use = earlier.filter(|earlier| !earlier.has_ended());
        let life = |facts: &Facts| Life {
            from: facts.from,
            until: facts.until,
        };
        let lives = in_use.filter_map(|earlier| {
            let facts = Facts::read(earlier.key().cert.first()?)?;
            Some(life(&facts))
        });
        Some(Self {
            life: life(&facts),
            renewal_id: facts.renewal_id(),
            names: wanted.iter().filter(covered).cloned().collect(),
            earlier: others.filter(served).cloned().collect(),
            lives: lives.chain([life(&facts)]).collect(),
        })
    }
}

/// A job that is under way.
struct Busy {
    /// The site.
    id: String,
    acme: Acme,
    /// For a job that panics and cannot say so itself.
    failure: Option<Arc<LastFailure>>,
    stop: AbortHandle,
}

/// Looks at all sites again and again.
struct Rounds {
    shared: Arc<Shared>,
    /// The `storage` folder that the states are from.
    folder: PathBuf,
    /// Those before it. They can have an earlier certificate that a site still needs.
    before: Vec<PathBuf>,
    states: HashMap<String, State>,
    jobs: JoinSet<Outcome>,
    busy: HashMap<Id, Busy>,
    /// The last content of the status file.
    status: Option<(PathBuf, Vec<Status>)>,
    /// The last problem that concerns all sites, and when it was reported.
    trouble: Option<(String, u64)>,
}

impl Rounds {
    fn new(shared: Arc<Shared>) -> Self {
        Self {
            shared,
            folder: PathBuf::new(),
            before: Vec::new(),
            states: HashMap::new(),
            jobs: JoinSet::new(),
            busy: HashMap::new(),
            status: None,
            trouble: None,
        }
    }

    async fn run(mut self) {
        let shared = Arc::clone(&self.shared);
        loop {
            let wait = self.round().unwrap_or_else(|failure| {
                self.trouble(format!("No site can get a certificate: {}", failure.why));
                LONGEST_WAIT
            });
            tokio::select! {
                () = sleep(Duration::from_secs(wait)) => {}
                () = shared.clock.moved.notified() => {}
                () = shared.live.reloaded() => self.reloaded(),
                Some(done) = self.jobs.join_next_with_id() => self.finished(done),
            }
        }
    }

    /// Report a problem that concerns all sites, but not every minute.
    fn trouble(&mut self, what: String) {
        let now = self.shared.clock.now();
        let known = self.trouble.as_ref();
        if known.is_none_or(|(old, at)| *old != what || now >= at + HOUR) {
            (self.shared.report)(&what);
            self.trouble = Some((what, now));
        }
    }

    fn reloaded(&mut self) {
        for job in self.busy.values() {
            if !is_wanted(&self.shared.live, &job.acme, &job.id) {
                job.stop.abort();
            }
        }
        let now = self.shared.clock.now();
        for state in self.states.values_mut() {
            if now >= state.last_try + RELOAD_PAUSE {
                state.next_try = state.next_try.min(now.max(state.wait_until));
            }
        }
    }

    fn finished(&mut self, done: Result<(Id, Outcome), JoinError>) {
        let id = match &done {
            Ok((id, _)) => *id,
            Err(error) => error.id(),
        };
        let Some(busy) = self.busy.remove(&id) else {
            return;
        };
        let Busy {
            id, acme, failure, ..
        } = busy;
        let now = self.shared.clock.now();
        if let (Err(error), Some(failure)) = (&done, failure) {
            if !error.is_cancelled() {
                failure.record(now);
            }
        }
        // The end of a job and a reload can come together. The other folder has a history of
        // its own, and this one is in the folder of the job.
        if acme.storage != self.folder {
            return;
        }
        match done {
            Ok((_, outcome)) => {
                match outcome.state {
                    Some(state) => drop(self.states.insert(outcome.id, state)),
                    // If the site comes back, its state is read again.
                    None => drop(self.states.remove(&outcome.id)),
                }
            }
            Err(error) => {
                if error.is_cancelled() {
                    self.states.remove(&id);
                    return;
                }
                // A bug. The site waits like after any other failure.
                let state = self.states.entry(id.clone()).or_default();
                state.failed(&Failure::new("Pitu made a mistake"), now, share());
                (self.shared.report)(&format!("Site {id}: Pitu made a mistake"));
            }
        }
    }

    /// Start what is due. Returns the seconds until something else may be.
    fn round(&mut self) -> Result<u64, Failure> {
        let (revision, dates) = self.shared.live.for_orders();
        let Some(acme) = &revision.config().acme else {
            self.states.clear();
            return Ok(HOUR);
        };
        if self.folder != acme.storage {
            // Like after a restart: only what this folder says is true for its certificates.
            // This comes first, because the folder can change while no other can be opened.
            self.states.clear();
            let old = mem::replace(&mut self.folder, acme.storage.clone());
            self.before.push(old);
            let new = &self.folder;
            self.before
                .retain(|old| old != new && *old != PathBuf::new());
        }
        let store = Store::open(&acme.storage)?;
        let now = self.shared.clock.now();
        // The clock can go back, and then this time would last too long.
        let hold_until = &self.shared.hold_until;
        hold_until.fetch_min(now + LONGEST_HOLD, Ordering::Relaxed);
        let mut next = now + LONGEST_WAIT;
        let mut due = Vec::new();
        let mut managed = BTreeMap::new();
        for site in &revision.config().sites {
            let id = site.id().into_owned();
            let wanted = wanted(site);
            if wanted.is_empty() || self.shared.live.provides(&id) {
                continue;
            }
            let state = self.states.entry(id.clone());
            let used = revision.certificates().of_site(&id);
            let state = state.or_insert_with(|| store.state(&id, used.map(|used| &**used.key())));
            let current = Current::of(&revision, &id, &wanted);
            let job = self.busy.values().find(|job| job.id == id);
            // One for another folder can still be there, and it saves nothing in this one.
            let saves_here = job.is_some_and(|job| job.acme.storage == acme.storage);
            let corrected = state.correct(now);
            if !saves_here {
                if corrected || state.save_due(now) {
                    let _ = store.save_or_retry(&id, state, now);
                }
                if let Some(at) = state.retry_save_at {
                    next = next.min(at);
                }
            }
            if job.is_none() {
                state.find_finished(&store, &id, revision.certificates(), share());
                state.want(&wanted);
                state.plan(current.as_ref(), share());
                let at = state.next_step(current.as_ref(), acme, now);
                let at = at.max(self.shared.hold_until.load(Ordering::Relaxed));
                if at <= now {
                    let until = current.as_ref().map_or(0, |current| current.life.until);
                    due.push((until, id.clone(), current.clone()));
                } else {
                    next = next.min(at);
                }
            }
            managed.insert(id, (wanted, current));
        }
        self.states.retain(|id, _| managed.contains_key(id));
        let status = self.write_status(&store, acme, &managed, now);

        self.begin(due, &store, acme, dates.as_deref())?;
        // Only whoever reads that file misses something, and the next round tries again. No
        // certificate has to wait for the other folder.
        let said = |what: &'static str| move |failure: Failure| format!("{what}: {}", failure.why);
        let status = status.map_err(said("The status of the certificates cannot be written"));
        let earlier = store.prepare_earlier();
        let earlier = earlier.map_err(said("Earlier certificates cannot be saved"));
        match status.and(earlier) {
            Ok(()) => self.trouble = None,
            Err(what) => self.trouble(what),
        }
        Ok(next.saturating_sub(now).max(1))
    }

    /// Order for these sites: the end of the certificate, the id and the certificate of now.
    fn begin(
        &mut self,
        mut due: Vec<(u64, String, Option<Current>)>,
        store: &Store,
        acme: &Acme,
        dates: Option<&Dates>,
    ) -> Result<(), Failure> {
        // First the sites without a certificate, then those with the least time.
        due.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        due.truncate(AT_ONCE.saturating_sub(self.jobs.len()));
        if !due.is_empty() {
            let http = Http::new(acme.directory_ca.as_deref())?;
            for (_, id, current) in due {
                let failure = dates.and_then(|dates| dates.failure(&id));
                let job = Job {
                    shared: Arc::clone(&self.shared),
                    http: http.clone(),
                    store: store.clone(),
                    before: self.before.clone(),
                    acme: acme.clone(),
                    state: self.states.get(&id).cloned().unwrap_or_default(),
                    id: id.clone(),
                    current,
                    failure: failure.clone(),
                    is_stopped: false,
                };
                let stop = self.jobs.spawn(job.run());
                let acme = acme.clone();
                let busy = Busy {
                    id,
                    acme,
                    failure,
                    stop,
                };
                self.busy.insert(busy.stop.id(), busy);
            }
        }
        Ok(())
    }

    fn write_status(
        &mut self,
        store: &Store,
        acme: &Acme,
        managed: &BTreeMap<String, (Vec<String>, Option<Current>)>,
        now: u64,
    ) -> Result<(), Failure> {
        let sites: Vec<_> = managed
            .iter()
            .filter_map(|(id, (wanted, current))| {
                let state = self.states.get(id)?;
                let next = state.order_at(current.as_ref(), acme);
                Some(Status::of(id, wanted, current.as_ref(), state, next, now))
            })
            .collect();
        let status = Some((acme.storage.clone(), sites));
        if self.status != status {
            if let Some((_, sites)) = &status {
                store.save_status(&status::File::new(sites, now))?;
            }
            self.status = status;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    /// The end of a job and a reload to another folder can come together.
    #[test]
    fn a_job_changes_nothing_for_another_folder() {
        let config = Config::parse("[[sites]]\nhost = 'shop.example.com'\nport = 1\n").unwrap();
        let shared = Shared {
            live: Arc::new(Live::new(config).unwrap()),
            clock: Arc::default(),
            report: Box::new(|_| {}),
            registering: tokio::sync::Mutex::default(),
            hold_until: AtomicU64::new(0),
        };
        let mut rounds = Rounds::new(Arc::new(shared));
        rounds.folder = "/new".into();
        let state = |issued_at| State {
            issued_at,
            ..State::default()
        };
        let runtime = runtime::Builder::new_current_thread().build().unwrap();
        for (storage, ending, expected) in [
            ("/old", "finished", Some(1)),
            ("/old", "stopped", Some(1)),
            ("/old", "cancelled", Some(1)),
            ("/old", "panicked", Some(1)),
            ("/new", "finished", Some(2)),
            ("/new", "stopped", None),
            ("/new", "cancelled", None),
        ] {
            rounds.states.insert("shop".into(), state(1));
            let done = runtime.block_on(async {
                let stop = rounds.jobs.spawn(async move {
                    assert_ne!(ending, "panicked", "a mistake for this test");
                    Outcome {
                        id: "shop".into(),
                        state: (ending == "finished").then(|| state(2)),
                    }
                });
                if ending == "cancelled" {
                    stop.abort();
                }
                let acme = Acme {
                    storage: storage.into(),
                    ..Acme::default()
                };
                let id = "shop".to_owned();
                let busy = Busy {
                    id,
                    acme,
                    failure: None,
                    stop,
                };
                rounds.busy.insert(busy.stop.id(), busy);
                rounds.jobs.join_next_with_id().await.unwrap()
            });
            rounds.finished(done);
            let left = rounds.states.get("shop");
            let is_as_expected = left.map(|state| (state.issued_at, state.failures));
            assert_eq!(
                is_as_expected,
                expected.map(|at| (at, 0)),
                "{storage} {ending}"
            );
            assert!(rounds.busy.is_empty(), "{storage} {ending}");
        }
    }

    #[test]
    fn a_failed_save_is_tried_again_during_the_pause() {
        use std::fs;

        use crate::certificates::Folder;

        let root = std::env::temp_dir().join(format!("pitu-retry-{}", std::process::id()));
        let store = Store::open(&root).unwrap();
        let config = Config::parse(&format!(
            "[acme]\nstorage = '{}'\n[[sites]]\nid = 'shop'\nhost = 'shop.example.com'\nport = 1\n",
            root.display()
        ))
        .unwrap();
        let acme = config.acme.clone().unwrap();
        let names = wanted(&config.sites[0]);
        let folder = Folder::new(root.join("manual")).unwrap();
        let (live, _) = Live::with_certificates(config, folder).unwrap();
        let shared = Arc::new(Shared {
            live: Arc::new(live),
            clock: Arc::default(),
            report: Box::new(|_| {}),
            registering: tokio::sync::Mutex::default(),
            hold_until: AtomicU64::new(0),
        });
        let ca = root.join("ca.pem");
        let issue = &order::issue::KINDS[0];
        fs::write(&ca, order::issue::issue(issue, &["example.com"]).1).unwrap();
        let mut state = State::default();
        state.want(&names);
        store.save_state("shop", &state).unwrap();
        let key = encoding::new_key().unwrap();
        let url = "https://example.com/order/0";
        state.order = Some(store::Open::new(url.into(), &acme, names, &key));
        let blocked = root.join("sites/.shop.json.new");
        fs::create_dir(&blocked).unwrap();
        let failure = store.save_state("shop", &state).unwrap_err();
        state.failed(&failure, shared.clock.now(), 0);
        let next = state.next_try;
        // Only the final save of the job is due. The issuer can wait.
        let job = Job {
            shared: Arc::clone(&shared),
            http: Http::new(Some(&ca)).unwrap(),
            store: store.clone(),
            before: Vec::new(),
            acme,
            state,
            id: "shop".into(),
            current: None,
            failure: None,
            is_stopped: false,
        };
        let mut rounds = Rounds::new(Arc::clone(&shared));
        rounds.folder = root.clone();
        let runtime = runtime::Builder::new_current_thread().build().unwrap();
        let outcome = runtime.block_on(job.run());
        rounds.states.insert(outcome.id, outcome.state.unwrap());
        shared.clock.forward(Duration::from_secs(MINUTE));
        rounds.round().unwrap();
        fs::remove_dir(&blocked).unwrap();
        rounds.round().unwrap();
        assert!(store.state("shop", None).order.is_none());
        shared.clock.forward(Duration::from_secs(MINUTE));
        rounds.round().unwrap();
        drop(rounds);
        let saved = Store::open(&root).unwrap().state("shop", None);
        assert_eq!(
            saved.order.as_ref().map(|open| open.url.as_str()),
            Some(url)
        );
        assert_eq!(saved.next_try, next);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_names_that_an_issuer_can_check_are_wanted() {
        let input = "[[sites]]\nhost = 'Shop.example.com'\naliases = ['localhost']\n\
                     redirect_from = ['WWW.shop.example.com', 'a.example.com']\nport = 1\n\
                     [[sites]]\nhost = 'localhost2'\nport = 2\n";
        let config = Config::parse(input).unwrap();
        let expected = ["a.example.com", "shop.example.com", "www.shop.example.com"];
        assert_eq!(wanted(&config.sites[0]), expected);
        assert_eq!(wanted(&config.sites[1]), [""; 0]);
    }
}
