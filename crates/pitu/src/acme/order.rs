//! What happens to one site: when it is due, and how it gets a certificate.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::sign::CertifiedKey;

use super::client::{Account, Client, Failure, Status};
use super::encoding::{new_key, pem, request};
use super::http::{Address, Http};
use super::schedule::{self, DAY, HOUR, Life, MINUTE, Situation, needs_help};
use super::store::{KEY, Open, Refused, Renewal, State, Store};
use super::{Current, Shared, share, wanted_site};
use crate::certificates::{CLOCK_ERROR, MOST_BYTES, certified, chain, covers};
use crate::config::Acme;
use crate::tls::Certificates;
use crate::x509::Facts;

/// The longest that one refusal of a busy issuer stops the other sites.
pub(super) const LONGEST_HOLD: u64 = MINUTE;
/// Names can be refused one after the other. More rounds are not worth it.
const MOST_ROUNDS: usize = 5;

impl State {
    /// Start over when the names of the site have changed.
    pub(super) fn want(&mut self, wanted: &[String]) {
        if self.wanted != wanted {
            wanted.clone_into(&mut self.wanted);
            self.refused.clear();
            self.so_far = None;
            self.failures = 0;
            self.error = None;
            self.next_try = self.wait_until;
        }
    }

    /// Saved times can lie far in the future, because the clock was ahead when Pitu wrote
    /// them. Nothing in the past is later than now, and no pause ends later than the
    /// longest one. A wait that is over is forgotten, or it could begin again when the clock
    /// goes back. True if this changed something.
    pub(super) fn correct(&mut self, now: u64) -> bool {
        let times = |state: &Self| {
            let check_at = state.renewal.as_ref().map(|renewal| renewal.check_at);
            let State {
                issued_at,
                last_try,
                next_try,
                wait_until,
                ..
            } = *state;
            (issued_at, last_try, next_try, wait_until, check_at)
        };
        let before = times(self);
        self.issued_at = self.issued_at.min(now);
        // Keep the pause we chose, including its random part. An issuer's
        // deadline, on the other hand, names a time on the clock.
        if self.last_try > now && self.wait_until <= now {
            self.next_try = self.next_try.saturating_sub(self.last_try - now);
        }
        self.last_try = self.last_try.min(now);
        let latest = now + schedule::LONGEST;
        self.next_try = self.next_try.min(latest);
        self.wait_until = if self.wait_until > now {
            self.wait_until.min(latest)
        } else {
            0
        };
        if let Some(renewal) = &mut self.renewal {
            renewal.check_at = renewal.check_at.min(latest);
        }
        before != times(self)
    }

    /// Choose a time to renew a certificate that has none yet.
    pub(super) fn plan(&mut self, current: Option<&Current>, share: u16) {
        let Some(current) = current else {
            self.renewal = None;
            return;
        };
        let known = self.renewal.as_ref();
        if known.is_none_or(|renewal| renewal.id != current.renewal_id) {
            self.renewal = Some(Renewal {
                id: current.renewal_id.clone(),
                at: schedule::renew_at(current.life, None, share),
                window: None,
                check_at: 0,
            });
        }
    }

    /// Use the window that the issuer suggests. The chosen time only changes
    /// when the window does.
    fn window(&mut self, life: Life, window: (u64, u64), share: u16) {
        if let Some(renewal) = &mut self.renewal {
            if renewal.window != Some(window) {
                renewal.window = Some(window);
                renewal.at = schedule::renew_at(life, Some(window), share);
            }
        }
    }

    /// Whether the certificate is from this issuer and covers every name,
    /// except those that the issuer refused.
    fn is_covered(&self, current: &Current, acme: &Acme) -> bool {
        let covered = |name| current.names.contains(name) || self.refused.contains(name);
        self.directory.as_ref() == Some(&acme.directory) && self.wanted.iter().all(covered)
    }

    /// When to renew this certificate at the earliest.
    fn renew_at(&self, current: &Current) -> Option<u64> {
        let least = self.issued_at + schedule::least_age(current.life);
        Some(self.renewal.as_ref()?.at.max(least))
    }

    pub(super) fn order_at(&self, current: Option<&Current>, acme: &Acme) -> u64 {
        let covered = current.filter(|current| self.is_covered(current, acme));
        let is_refused = !self.refused.is_empty();
        // After a success only the refused names wait for the next attempt. That is no
        // reason to wait for a certificate that is missing, or from another issuer.
        let (refused, not_before) = if is_refused && self.failures == 0 {
            (Some(self.next_try), self.wait_until)
        } else {
            let not_before = self.next_try.max(self.wait_until);
            (is_refused.then_some(0), not_before)
        };
        schedule::order_at(Situation {
            renew_at: covered.and_then(|current| self.renew_at(current)),
            refused,
            not_before,
        })
    }

    /// When to ask about the renewal, if there is something to ask.
    fn check_at(&self, current: Option<&Current>, acme: &Acme, now: u64) -> Option<u64> {
        let current = current.filter(|current| self.is_covered(current, acme))?;
        let renewal = self.renewal.as_ref()?;
        // RFC 9773, section 4.3: not after the end of the certificate.
        let useful = renewal.id.is_some() && now < current.life.until;
        useful.then_some(renewal.check_at.max(self.wait_until))
    }

    /// When there is something to do for this site.
    pub(super) fn next_step(&self, current: Option<&Current>, acme: &Acme, now: u64) -> u64 {
        let order = self.order_at(current, acme);
        self.check_at(current, acme, now)
            .map_or(order, |check| check.min(order))
    }

    /// The certificate of the open order can be in use already, if Pitu stopped before it
    /// noted that. Nobody has to ask the issuer, because every order has a key of its own.
    /// In a copy of the folder that has only the order, the certificate is still missing.
    pub(super) fn find_finished(
        &mut self,
        store: &Store,
        id: &str,
        certificates: &Certificates,
        share: u16,
    ) {
        let Some(used) = certificates.of_site(id) else {
            return;
        };
        let is_done = |open: &mut Open| open.is_for(used.key()) && store.has(id, used.key());
        let Some(open) = self.order.take_if(is_done) else {
            return;
        };
        // The certificate can name an earlier time than that of its order.
        self.finished(open.directory, self.last_try);
        let so_far = self.so_far.take().unwrap_or_default();
        self.refuse(so_far);
        self.succeeded(certificates, share);
    }

    /// Only refused names wait for another attempt, counted from the last one.
    fn succeeded(&mut self, certificates: &Certificates, share: u16) {
        self.failures = 0;
        self.next_try = 0;
        if !self.refused.is_empty() {
            // The first of the earlier certificates that still serve them.
            let served = self.refused.iter();
            let end = served
                .filter_map(|name| certificates.find(name)?.end())
                .min();
            let left = end.map(|end| end.saturating_sub(self.last_try));
            self.next_try = self.last_try + schedule::refused_pause(left, share);
        }
    }

    /// There is a new certificate, and its order needs nothing more.
    fn finished(&mut self, directory: String, now: u64) {
        self.order = None;
        self.directory = Some(directory);
        self.issued_at = now;
        self.renewal = None;
    }

    /// Keep what the issuer refused, at the end of an attempt that worked.
    fn refuse(&mut self, so_far: Refused) {
        self.so_far = None;
        self.refused = so_far.names;
        self.error = (!so_far.why.is_empty()).then(|| so_far.why.join(" "));
    }

    /// The issuer names a time to wait. It does not end an earlier one that is longer.
    fn wait(&mut self, until: u64) {
        self.wait_until = self.wait_until.max(until);
    }

    /// Count a failure and choose the time for the next attempt.
    pub(super) fn failed(&mut self, failure: &Failure, now: u64, share: u16) {
        self.failures = self.failures.saturating_add(1);
        self.last_try = now;
        self.error = Some(failure.why.clone());
        let own = schedule::pause(self.failures, share);
        let pause = match failure.wait {
            // The issuer knows best, but an issuer that is always busy must
            // not be asked every minute.
            Some(wait) => {
                self.wait(now + wait);
                let least = if self.failures > 3 { own } else { MINUTE };
                wait.max(least) + u64::from(share) * MINUTE / u64::from(u16::MAX)
            }
            None => own,
        };
        self.next_try = now + pause;
    }
}

/// One visit to the issuer for one site.
pub(super) struct Job {
    pub shared: Arc<Shared>,
    pub http: Http,
    pub store: Store,
    /// The folders before this one.
    pub before: Vec<PathBuf>,
    pub acme: Acme,
    pub id: String,
    pub state: State,
    pub current: Option<Current>,
    pub failure: Option<Arc<crate::metrics::LastFailure>>,
    /// The configuration changed, and nobody wants the certificate any more.
    pub is_stopped: bool,
}

pub(super) struct Outcome {
    pub id: String,
    /// Absent if the job was stopped. What it saved last is still true.
    pub state: Option<State>,
}

impl Job {
    pub(super) async fn run(mut self) -> Outcome {
        let mut client = self.ask_when_to_renew().await;
        let now = self.shared.clock.now();
        if self.state.order_at(self.current.as_ref(), &self.acme) <= now {
            let result = self.order(&mut client).await;
            if self.is_stopped {
                return Outcome {
                    id: self.id,
                    state: None,
                };
            }
            self.settle(result, self.shared.clock.now());
        }
        let now = self.shared.clock.now();
        if let Err(failure) = self.store.save_or_retry(&self.id, &mut self.state, now) {
            self.report(&failure.why);
        }
        Outcome {
            id: self.id,
            state: Some(self.state),
        }
    }

    fn report(&self, text: &str) {
        (self.shared.report)(&format!("Site {}: {text}", self.id));
    }

    /// ACME Renewal Information, RFC 9773. Without an answer the time that Pitu
    /// chose stays, so this is never a failure of the site.
    async fn ask_when_to_renew(&mut self) -> Option<Client> {
        let now = self.shared.clock.now();
        let current = self.current.as_ref();
        let due = self.state.check_at(current, &self.acme, now);
        let (life, id) = match current {
            Some(Current {
                life,
                renewal_id: Some(id),
                ..
            }) if due.is_some_and(|due| due <= now) => (*life, id.clone()),
            _ => return None,
        };
        let opened = Client::open(self.http.clone(), &self.acme.directory).await;
        let (client, answer) = match opened {
            Ok(client) => {
                let answer = client.renewal(&id).await;
                (Some(client), answer)
            }
            Err(failure) => (None, Err(failure)),
        };
        let wait = match answer {
            Ok(Some((window, wait))) => {
                self.state.window(life, window, share());
                wait
            }
            Ok(None) => DAY,
            Err(_) => 6 * HOUR,
        };
        if let Some(renewal) = &mut self.state.renewal {
            renewal.check_at = now + wait;
        }
        client
    }

    /// Record the end of an attempt, and tell the operator.
    fn settle(&mut self, result: Result<Option<Life>, Failure>, now: u64) {
        if let Some(failure) = &self.failure {
            let refused = result.is_err() || !self.state.refused.is_empty();
            if refused && !self.shared.live.provides(&self.id) {
                failure.record(now);
            }
        }
        match result {
            Ok(new) => {
                self.state.last_try = now;
                let revision = self.shared.live.current();
                self.state.succeeded(revision.certificates(), share());
                if let Some(life) = new {
                    let names = |name: &&String| !self.state.refused.contains(name);
                    let names: Vec<_> = self.state.wanted.iter().filter(names).cloned().collect();
                    let until = date(life.until);
                    let names = names.join(", ");
                    self.report(&format!("certificate for {names}, valid until {until}"));
                }
                if let Some(why) = &self.state.error {
                    let is_served = |name: &&String| revision.certificates().find(name).is_some();
                    let refused = self.state.refused.iter().cloned();
                    let (served, none): (Vec<_>, Vec<_>) =
                        refused.partition(|name| is_served(&name));
                    if !none.is_empty() {
                        let none = none.join(", ");
                        self.report(&format!("no certificate for {none}: {why}"));
                    }
                    if !served.is_empty() {
                        let served = served.join(", ");
                        self.report(&format!("an earlier certificate stays for {served}: {why}"));
                    }
                }
            }
            Err(failure) => {
                if let Some(wait) = failure.wait {
                    let until = now + wait.min(LONGEST_HOLD);
                    self.shared.hold_until.fetch_max(until, Ordering::Relaxed);
                }
                if self.state.order.is_none() {
                    // The next attempt asks for all names again.
                    self.state.so_far = None;
                }
                self.state.failed(&failure, now, share());
                let life = self.current.as_ref().map(|current| current.life);
                let next = self.state.order_at(self.current.as_ref(), &self.acme);
                self.report(&message(&self.state, life, next, now));
            }
        }
    }

    /// Get a certificate for as many names as possible. Returns nothing if the
    /// current one is still the best.
    async fn order(&mut self, client: &mut Option<Client>) -> Result<Option<Life>, Failure> {
        let mut client = match client.take() {
            Some(client) => client,
            None => Client::open(self.http.clone(), &self.acme.directory).await?,
        };
        client.check_profile(self.acme.profile.as_deref())?;
        let account = self.account(&mut client).await?;
        // Pitu can have stopped between two orders of the same attempt.
        let so_far = self.state.so_far.take();
        let profile = self.acme.profile.clone().unwrap_or_default();
        self.state.so_far = so_far
            .filter(|so_far| so_far.directory == self.acme.directory && so_far.profile == profile);
        let mut so_far = self.state.so_far.clone().unwrap_or_else(|| Refused {
            directory: self.acme.directory.clone(),
            profile,
            ..Refused::default()
        });
        let mut names = self.state.wanted.clone();
        names.retain(|name| !so_far.names.contains(name));
        for _ in 0..MOST_ROUNDS {
            let failure = match self.certificate(&mut client, &account, &names).await {
                Ok(life) => {
                    self.state.refuse(so_far);
                    return Ok(Some(life));
                }
                Err(failure) if failure.kind == "accountDoesNotExist" => {
                    self.forget_account()?;
                    return Err(failure);
                }
                Err(failure) => failure,
            };
            let before = names.len();
            let (bad, good): (Vec<_>, Vec<_>) = names
                .into_iter()
                .partition(|name| failure.names.contains(name));
            if good.is_empty() || good.len() == before {
                return Err(failure);
            }
            names = good;
            so_far.names.extend(bad);
            so_far.why.push(failure.why);
            let now = self.shared.clock.now();
            if let Some(wait) = failure.wait {
                self.state.wait(now + wait);
            }
            // The certificate already covers the others and is not due.
            if let Some(current) = &self.current {
                let same = self.state.directory.as_ref() == Some(&self.acme.directory);
                let covered = names.iter().all(|name| current.names.contains(name));
                let renew_at = self.state.renew_at(current);
                if same && covered && renew_at.is_some_and(|at| now < at) {
                    self.state.refuse(so_far);
                    return Ok(None);
                }
            }
            self.state.so_far = Some(so_far.clone());
            self.store.save_state(&self.id, &self.state)?;
        }
        Err(Failure::new(so_far.why.join(" ")))
    }

    /// The account with the issuer, registered if it is new.
    async fn account(&self, client: &mut Client) -> Result<Account, Failure> {
        let _registering = self.shared.registering.lock().await;
        let mut saved = self.store.account(&self.acme.directory)?;
        let mut account = Account::new(&saved.key()?, saved.url.clone())?;
        let email = self.acme.email.as_deref();
        if account.url.is_none() {
            let (url, was_there) = client.register(&account, email).await?;
            account.url = Some(url.clone());
            saved.url = Some(url);
            saved.email = email.map(str::to_owned);
            // Pitu can have stopped before it saved an account with an earlier address.
            saved.is_email_open = was_there;
            self.store.save_account(&saved)?;
        }
        if saved.is_email_open || saved.email.as_deref() != email {
            // Only messages depend on it, so certificates do not wait for it. What the
            // issuer does not take is sent again with the next attempt.
            match client.change_email(&account, email).await {
                Ok(()) => {
                    saved.email = email.map(str::to_owned);
                    saved.is_email_open = false;
                    self.store.save_account(&saved)?;
                }
                Err(failure) => self.report(&format!(
                    "the account keeps its email address: {}",
                    failure.why
                )),
            }
        }
        Ok(account)
    }

    /// The issuer does not know the account any more. The next attempt registers
    /// the same key again.
    fn forget_account(&self) -> Result<(), Failure> {
        let mut saved = self.store.account(&self.acme.directory)?;
        saved.url = None;
        self.store.save_account(&saved)
    }

    /// Continue the open order for these names, or make a new one.
    async fn certificate(
        &mut self,
        client: &mut Client,
        account: &Account,
        names: &[String],
    ) -> Result<Life, Failure> {
        let directory = &self.acme.directory;
        let open = self.state.order.take();
        let profile = self.acme.profile.as_deref();
        let open = open.filter(|open| {
            open.names == names && open.directory == *directory && open.has_profile(profile)
        });
        if let Some(open) = open {
            match self.complete(client, account, open).await {
                // It ended while Pitu was away, perhaps because nobody was
                // there to answer. That says nothing about the names.
                Err(failure) if failure.over => {}
                result => return result,
            }
        }
        let key = new_key().map_err(|_| Failure::new("A key could not be made"))?;
        // An order that Pitu cannot save would be made again after each restart. This also
        // removes the one before it.
        self.store.save_state(&self.id, &self.state)?;
        let url = self.new_order(client, account, names).await?;
        let open = Open::new(url, &self.acme, names.to_vec(), &key);
        self.complete(client, account, open).await
    }

    async fn new_order(
        &self,
        client: &mut Client,
        account: &Account,
        names: &[String],
    ) -> Result<String, Failure> {
        let profile = self.acme.profile.as_deref();
        // It tells the issuer that this is a renewal, which can lift limits.
        let same = self.state.directory.as_ref() == Some(&self.acme.directory);
        let current = self.current.as_ref().filter(|_| same);
        let replaces = current.and_then(|current| current.renewal_id.as_deref());
        let result = client.order(account, names, profile, replaces).await;
        match result {
            // The field only helps. An order without it can still work.
            Err(failure)
                if replaces.is_some()
                    && ["alreadyReplaced", "malformed", "unauthorized"]
                        .contains(&failure.kind.as_str()) =>
            {
                client.order(account, names, profile, None).await
            }
            result => result,
        }
    }

    /// Take an order to its end. While it can be continued, it stays saved.
    async fn complete(
        &mut self,
        client: &mut Client,
        account: &Account,
        open: Open,
    ) -> Result<Life, Failure> {
        self.state.order = Some(open.clone());
        self.state.last_try = self.shared.clock.now();
        self.store.save_state(&self.id, &self.state)?;
        let result = self.follow(client, account, &open).await;
        if result.as_ref().is_err_and(|failure| failure.over) {
            self.state.order = None;
        }
        let (text, life) = result?;
        // If this fails, the next attempt downloads the same certificate.
        let file = self.store.certificate(&self.id, &text)?;
        let shared = &self.shared;
        let now = shared.clock.now();
        let mut unsaved = None;
        let problems = shared.live.replace(&self.id, now, || {
            let revision = shared.live.current();
            match wanted_site(&revision, &shared.live, &self.acme, &self.id) {
                Some(site) => {
                    let certificates = revision.certificates();
                    let used = certificates.of_site(&self.id);
                    let used = used.into_iter().chain(certificates.earlier(&self.id));
                    let used: Vec<_> = used.map(|used| Arc::clone(used.key())).collect();
                    let place = self
                        .store
                        .place(file, site, &text, now, &self.before, &used);
                    unsaved = place?;
                    Ok(true)
                }
                None => Ok(false),
            }
        })?;
        if let Some(why) = unsaved {
            self.report(&why);
        }
        let Some(problems) = problems else {
            self.is_stopped = true;
            return Err(Failure::new("The configuration changed"));
        };
        // The state is saved when the job ends. If that fails, the certificate is in use
        // all the same, and a restart finds the order that it belongs to.
        self.state.finished(self.acme.directory.clone(), now);
        let revision = self.shared.live.current();
        let used = revision.certificates().of_site(&self.id);
        // A file that somebody added meanwhile may end soon. That is no failure of the order.
        let problem = problems.iter().find(|problem| !problem.is_advice());
        let problem = problem.map(ToString::to_string);
        check_use(&open, used.map(|used| &**used.key()), problem).map(|()| life)
    }

    async fn follow(
        &self,
        client: &mut Client,
        account: &Account,
        open: &Open,
    ) -> Result<(String, Life), Failure> {
        let address = Address::parse(&open.url)?;
        let order = client.state(account, &address).await?;
        if order.status == Status::Pending {
            let challenges = self.shared.live.challenges();
            let answer = |host: &str, token: &str, text: &str| challenges.wait(host, token, text);
            client.prove(account, &order, &open.names, answer).await?;
        }
        let key = open.key()?;
        let broken = |_| Failure::over("The key of the order cannot be used");
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &key);
        let pair = pair.map_err(broken)?;
        let request = request(&pair, &open.names);
        let request = request.map_err(|_| Failure::new("A request could not be signed"))?;
        let answer = client.finish(account, &address, &request).await?;
        accept(&answer, &key, &open.names, self.shared.clock.now()).map_err(Failure::over)
    }
}

/// Check a certificate before it replaces another one. Returns the content of
/// its file.
fn accept(
    answer: &[u8],
    key: &[u8],
    names: &[String],
    now: u64,
) -> Result<(String, Life), &'static str> {
    let chain = chain(answer).map_err(|_| "The issuer sent no valid certificate")?;
    let mut text = pem(KEY, key);
    for part in &chain {
        text.push_str(&pem("CERTIFICATE", part));
    }
    if text.len() as u64 > MOST_BYTES {
        return Err("The issuer sent a certificate that is too large");
    }
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.to_vec()));
    let pair = certified(chain, key, &default_provider());
    let pair = pair.map_err(|_| "The issuer sent a certificate for another key")?;
    let covers = covers(&pair);
    if !names.iter().all(|name| covers(name)) {
        return Err("The issuer sent a certificate for other names");
    }
    let facts = pair.cert.first().and_then(|first| Facts::read(first));
    let facts = facts.ok_or("The issuer sent a certificate without dates")?;
    if facts.until <= now || facts.from > now + CLOCK_ERROR {
        return Err("The issuer sent a certificate that is not valid today");
    }
    let life = Life {
        from: facts.from,
        until: facts.until,
    };
    Ok((text, life))
}

fn date(seconds: u64) -> String {
    // Later dates have no such format.
    let seconds = std::time::Duration::from_secs(seconds.min(253_402_300_799));
    httpdate::fmt_http_date(std::time::UNIX_EPOCH + seconds)
}

/// A length of time in words, rounded down.
fn words(seconds: u64) -> String {
    let (count, unit) = if seconds < 2 * MINUTE {
        (seconds, "seconds")
    } else if seconds < 2 * HOUR {
        (seconds / MINUTE, "minutes")
    } else if seconds < 2 * DAY {
        (seconds / HOUR, "hours")
    } else {
        (seconds / DAY, "days")
    };
    format!("{count} {unit}")
}

/// One line for the log about a failed attempt.
fn message(state: &State, life: Option<Life>, next: u64, now: u64) -> String {
    let what = if life.is_some() {
        "the certificate was not renewed"
    } else {
        "there is no certificate yet"
    };
    let count = match state.failures {
        ..=1 => String::new(),
        count => format!(" ({count} failures in a row)"),
    };
    let why = state.error.as_deref().unwrap_or_default();
    let why = why.trim_end_matches('.');
    let end = match life.map(|life| life.until) {
        Some(until) if until > now => format!(" It expires in {}.", words(until - now)),
        Some(_) => " It has expired.".to_owned(),
        None => String::new(),
    };
    let next = words(next.saturating_sub(now));
    let help = if needs_help(state.failures, life, now) {
        " Please check this site."
    } else {
        ""
    };
    format!("{what}{count}: {why}.{end} Next attempt in {next}.{help}")
}

/// Whether the certificate of an order is in use. A problem can also be about another
/// file, or leave the last certificate in its place.
fn check_use(
    open: &Open,
    used: Option<&CertifiedKey>,
    problem: Option<String>,
) -> Result<(), Failure> {
    match problem {
        Some(problem) if !used.is_some_and(|used| open.is_for(used)) => Err(Failure::new(problem)),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "../../tests/issue/mod.rs"]
pub(super) mod issue;

#[cfg(test)]
mod tests {
    use rustls::crypto::aws_lc_rs::sign::any_supported_type;
    use rustls::pki_types::pem::PemObject;

    use super::*;

    #[test]
    fn a_problem_counts_unless_the_new_certificate_is_in_use() {
        // Both have the same names and dates.
        let [(open, new), (_, last)] = [(); 2].map(|()| {
            let (certificate, _, key) = issue::issue(&issue::KINDS[0], &["a.example.com"]);
            let key = PrivatePkcs8KeyDer::from_pem_slice(key.as_bytes()).unwrap();
            let open = Open::new(
                String::new(),
                &Acme::default(),
                Vec::new(),
                key.secret_pkcs8_der(),
            );
            let key = any_supported_type(&PrivateKeyDer::Pkcs8(key)).unwrap();
            (open, CertifiedKey::new(vec![certificate.into()], key))
        });
        let problem = || Some("no".to_owned());
        assert_eq!(
            check_use(&open, Some(&last), problem()).unwrap_err().why,
            "no"
        );
        assert_eq!(check_use(&open, None, problem()).unwrap_err().why, "no");
        assert!(check_use(&open, Some(&new), problem()).is_ok());
        assert!(check_use(&open, None, None).is_ok());
    }

    const ISSUER: &str = "https://acme.example.com/directory";

    fn acme(directory: &str) -> Acme {
        Acme {
            directory: directory.into(),
            ..Acme::default()
        }
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|&name| name.into()).collect()
    }

    fn current(covered: &[&str]) -> Current {
        Current {
            life: Life {
                from: 1000 * DAY,
                until: 1006 * DAY,
            },
            renewal_id: Some("a.b".into()),
            names: names(covered),
            earlier: Vec::new(),
            lives: Vec::new(),
        }
    }

    fn state(wanted: &[&str]) -> State {
        let mut state = State {
            directory: Some(ISSUER.into()),
            issued_at: 1000 * DAY,
            ..State::default()
        };
        state.want(&names(wanted));
        state.plan(Some(&current(wanted)), u16::MAX);
        state
    }

    #[test]
    fn a_site_is_due_without_a_complete_certificate_of_this_issuer() {
        let site = state(&["a.example.com", "b.example.com"]);
        let full = current(&["a.example.com", "b.example.com"]);
        let part = current(&["a.example.com"]);
        let at = |current, issuer| site.order_at(current, &acme(issuer));
        assert_eq!(at(Some(&full), ISSUER), 1004 * DAY);
        assert_eq!(at(Some(&part), ISSUER), 0);
        assert_eq!(at(None, ISSUER), 0);
        assert_eq!(at(Some(&full), "https://other.example.com/directory"), 0);
    }

    #[test]
    fn a_renewal_does_not_wait_for_refused_names_but_for_the_issuer() {
        let mut site = state(&["a.example.com", "b.example.com"]);
        site.refused = names(&["b.example.com"]);
        let part = current(&["a.example.com"]);
        site.plan(Some(&part), u16::MAX);
        for (next_try, wait_until, expected) in [
            (1002 * DAY, 0, 1002 * DAY),
            (1005 * DAY, 0, 1004 * DAY),
            (1005 * DAY, 1004 * DAY + 5, 1004 * DAY + 5),
        ] {
            (site.next_try, site.wait_until) = (next_try, wait_until);
            assert_eq!(site.order_at(Some(&part), &acme(ISSUER)), expected);
            // Another issuer refused nothing.
            let other = acme("https://other.example.com/directory");
            assert_eq!(site.order_at(Some(&part), &other), wait_until);
        }
        site.failures = 1;
        assert_eq!(site.order_at(None, &acme(ISSUER)), 1005 * DAY);
        // The issuer named a time for a refused name, and then the others failed.
        site.next_try = 1003 * DAY;
        assert_eq!(site.order_at(None, &acme(ISSUER)), 1004 * DAY + 5);
    }

    #[test]
    fn a_new_name_starts_over_but_respects_the_issuer() {
        let mut site = state(&["a.example.com"]);
        let busy = Failure {
            wait: Some(500),
            ..Failure::new("busy")
        };
        site.failed(&busy, 100, 0);
        assert_eq!(
            (site.failures, site.wait_until, site.next_try),
            (1, 600, 600)
        );
        site.so_far = Some(Refused::default());
        site.want(&names(&["a.example.com"]));
        assert_eq!((site.failures, site.so_far.is_some()), (1, true));
        site.want(&names(&["b.example.com"]));
        assert_eq!((site.failures, site.next_try), (0, 600));
        assert_eq!(site.so_far, None);
    }

    #[test]
    fn a_clock_that_goes_back_delays_nothing_for_long() {
        let now = 1000 * DAY;
        let longest = 30 * HOUR;
        // What was saved, and what counts.
        for (saved, expected) in [
            (0, 0),
            (now - DAY, now - DAY),
            (now + longest, now + longest),
            (now + longest + 1, now + longest),
            (now + 3000 * DAY, now + longest),
            (u64::MAX, now + longest),
        ] {
            let mut site = state(&["a.example.com"]);
            site.issued_at = saved;
            site.last_try = saved;
            site.next_try = saved;
            site.wait_until = saved;
            site.renewal.as_mut().unwrap().check_at = saved;
            let renew_at = site.renewal.as_ref().unwrap().at;
            site.correct(now);
            let renewal = site.renewal.as_ref().unwrap();
            assert_eq!(
                (site.issued_at, site.last_try),
                (saved.min(now), saved.min(now))
            );
            // A wait that is over does not come back when the clock goes back.
            let wait = if saved > now { expected } else { 0 };
            assert_eq!((site.next_try, site.wait_until), (expected, wait));
            // The dates of the certificate give this one, and not the clock.
            assert_eq!((renewal.check_at, renewal.at), (expected, renew_at));
            // More rounds move nothing.
            let before = site.clone();
            site.correct(now + MINUTE);
            assert_eq!(site.next_try, before.next_try);
        }
    }

    #[test]
    fn a_corrected_clock_keeps_the_chosen_pause() {
        let failed = 1001 * DAY;
        let now = failed - DAY + MINUTE;
        for wait in [Some(HOUR), None] {
            for restart in [false, true] {
                for share in [0, 12345, u16::MAX] {
                    let mut site = State::default();
                    site.failed(
                        &Failure {
                            wait,
                            ..Failure::new("busy")
                        },
                        failed,
                        share,
                    );
                    let chosen = site.next_try - failed;
                    if restart {
                        let saved = serde_json::to_vec(&site).unwrap();
                        site = serde_json::from_slice(&saved).unwrap();
                    }
                    site.correct(now);
                    let next = site.order_at(None, &acme(ISSUER));
                    if let Some(wait) = wait {
                        assert!(next >= failed + wait);
                    } else {
                        assert_eq!(next, now + chosen);
                    }
                    assert!(!site.correct(now + MINUTE));
                }
            }
        }
    }

    #[test]
    fn a_corrected_pause_never_grows_even_with_broken_dates() {
        let now = 1000 * DAY;
        for last_try in [now + 1, now + DAY, u64::MAX - MINUTE, u64::MAX] {
            for next_try in [0, now, last_try - 1, last_try, u64::MAX] {
                let mut site = State {
                    last_try,
                    next_try,
                    ..State::default()
                };
                site.correct(now);
                let pause = next_try.saturating_sub(last_try);
                assert_eq!(
                    site.next_try.saturating_sub(now),
                    pause.min(schedule::LONGEST)
                );
            }
        }
    }

    #[test]
    fn no_pause_is_longer_than_a_corrected_one() {
        for failures in 1..20 {
            assert!(schedule::pause(failures, u16::MAX) <= schedule::LONGEST);
        }
        assert_eq!(schedule::refused_pause(None, u16::MAX), schedule::LONGEST);
        for wait in [0, MINUTE, DAY] {
            let mut site = State::default();
            for _ in 0..9 {
                let busy = Failure {
                    wait: Some(wait),
                    ..Failure::new("busy")
                };
                site.failed(&busy, 0, u16::MAX);
                assert!(site.next_try <= schedule::LONGEST);
            }
        }
    }

    #[test]
    fn an_issuer_that_is_always_busy_is_asked_less_and_less() {
        let mut site = State::default();
        let busy = Failure {
            wait: Some(0),
            ..Failure::new("busy")
        };
        let mut pauses = Vec::new();
        for _ in 0..9 {
            site.failed(&busy, 0, 0);
            pauses.push(site.next_try / MINUTE);
        }
        assert_eq!(pauses, [1, 1, 1, 80, 160, 320, 360, 360, 360]);
    }

    #[test]
    fn the_time_to_renew_only_moves_with_the_window() {
        let mut site = state(&["a.example.com"]);
        let life = current(&[]).life;
        let window = (1002 * DAY, 1003 * DAY);
        site.window(life, window, 0);
        site.window(life, window, u16::MAX);
        assert_eq!(site.renewal.as_ref().unwrap().at, 1002 * DAY);
        site.window(life, (1001 * DAY, 1003 * DAY), 0);
        assert_eq!(site.renewal.as_ref().unwrap().at, 1001 * DAY);
        site.plan(Some(&current(&["a.example.com"])), 0);
        assert_eq!(site.renewal.as_ref().unwrap().at, 1001 * DAY);
        let next = Current {
            renewal_id: Some("a.c".into()),
            ..current(&["a.example.com"])
        };
        site.plan(Some(&next), u16::MAX);
        assert_eq!(site.renewal.unwrap().at, 1004 * DAY);
    }

    #[test]
    fn messages_say_what_happened_and_what_follows() {
        let mut site = state(&["a.example.com"]);
        let life = current(&[]).life;
        site.failed(&Failure::new("No route."), 1004 * DAY, 0);
        assert_eq!(
            message(&site, Some(life), site.next_try, 1004 * DAY),
            "the certificate was not renewed: No route. It expires in 2 days. Next attempt in \
             10 minutes."
        );
        site.failures = 2;
        site.failed(&Failure::new("No route."), 1004 * DAY + 1, 0);
        assert_eq!(
            message(&site, Some(life), site.next_try, 1004 * DAY + 1),
            "the certificate was not renewed (3 failures in a row): No route. It expires in 47 \
             hours. Next attempt in 40 minutes. Please check this site."
        );
        assert!(
            message(&site, None, site.next_try, 0)
                .starts_with("there is no certificate yet (3 failures")
        );
        assert!(
            message(&site, Some(life), site.next_try, 1006 * DAY).contains(" It has expired. ")
        );
    }

    #[test]
    fn a_certificate_has_to_be_one() {
        let key = new_key().unwrap();
        for answer in [
            "",
            "<html>",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
        ] {
            assert!(accept(answer.as_bytes(), &key, &[], 0).is_err(), "{answer}");
        }
    }

    #[test]
    fn a_certificate_that_could_not_be_read_again_is_refused() {
        let names = ["a.example.com"];
        let dates = ["20260101000000Z", "20400101000000Z"];
        let (certificate, key) = issue::issue_between(&names, dates);
        let key = PrivatePkcs8KeyDer::from_pem_slice(key.as_bytes()).unwrap();
        let key = key.secret_pkcs8_der();
        let accepted = |count: usize| {
            let answer = certificate.repeat(count);
            accept(
                answer.as_bytes(),
                key,
                &names.map(String::from),
                1_800_000_000,
            )
        };
        let saved = accepted(1).unwrap().0.len();
        // The answer fits, but not together with its key.
        let most = usize::try_from(MOST_BYTES).unwrap();
        let count = most / certificate.len();
        assert!(certificate.len() * count <= most && saved > certificate.len());
        let error = accepted(count).unwrap_err();
        assert_eq!(error, "The issuer sent a certificate that is too large");
        assert!(accepted(count - 2).is_ok());
    }
}

#[cfg(test)]
mod metrics;
