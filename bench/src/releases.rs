//! Which port serves each site, and which requests still depend on it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use pitu::config::Config;
use tokio::sync::{Mutex, Notify};
use tokio::time::timeout;

/// One release of a site, from the moment it is first considered.
#[derive(Debug)]
pub struct Release {
    /// Port of the application on 127.0.0.1.
    pub port: u16,
    /// Unique within the process, so a reused port is never mistaken for an old release.
    pub id: u64,
    requests: AtomicUsize,
    idle: Notify,
}

impl Release {
    fn new(port: u16) -> Arc<Self> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Arc::new(Self {
            port,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            requests: AtomicUsize::new(0),
            idle: Notify::new(),
        })
    }

    /// Wait for outstanding requests and return how many remain at the limit.
    async fn drain(&self, limit: Duration) -> usize {
        let idle = async {
            loop {
                let notified = self.idle.notified();
                if self.requests.load(Ordering::Acquire) == 0 {
                    return;
                }
                notified.await;
            }
        };
        match timeout(limit, idle).await {
            Ok(()) => 0,
            Err(_) => self.requests.load(Ordering::Acquire),
        }
    }
}

/// Pins one request to the release that was active when it arrived.
#[derive(Debug)]
pub struct Lease(Arc<Release>);

impl Lease {
    fn new(release: &Arc<Release>) -> Self {
        release.requests.fetch_add(1, Ordering::AcqRel);
        Self(Arc::clone(release))
    }

    /// The release this request must use until it finishes.
    pub fn release(&self) -> &Release {
        &self.0
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.0.requests.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

/// What happened to a requested switch.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The candidate serves new requests. The old process may stop once `outstanding` is zero.
    Switched {
        /// Requests still using the old release.
        outstanding: usize,
    },
    /// The candidate never received traffic.
    Rejected(String),
    /// The candidate received traffic and then failed verification.
    RolledBack {
        /// Requests still using the candidate.
        outstanding: usize,
        /// The failed check.
        reason: String,
    },
}

/// The two health checks around a switch.
pub trait Checks: Sync {
    /// Ask the candidate directly.
    fn candidate(&self, host: &str, port: u16) -> impl Future<Output = Result<(), String>> + Send;
    /// Ask through the public route, after the candidate became active.
    fn route(&self, host: &str) -> impl Future<Output = Result<(), String>> + Send;
}

#[derive(Debug)]
struct Site {
    active: RwLock<Arc<Release>>,
    switching: Mutex<()>,
}

impl Site {
    fn active(&self) -> Arc<Release> {
        Arc::clone(&self.active.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Leases are taken under the read lock, so none can start on the old
    /// release once this returns.
    fn publish(&self, release: &Arc<Release>) {
        *self.active.write().unwrap_or_else(PoisonError::into_inner) = Arc::clone(release);
    }
}

/// The active release of every site, by primary host.
#[derive(Debug)]
pub struct Releases {
    sites: HashMap<String, Site>,
}

impl Releases {
    /// Start with the ports in a validated configuration. A site without one has no release here.
    pub fn new(config: &Config) -> Self {
        let sites = config
            .sites
            .iter()
            .filter_map(|site| {
                let state = Site {
                    active: RwLock::new(Release::new(site.port?)),
                    switching: Mutex::new(()),
                };
                Some((site.host.clone(), state))
            })
            .collect();
        Self { sites }
    }

    /// Pin a request to the site's active release.
    pub fn lease(&self, host: &str) -> Option<Lease> {
        let active = &self.sites.get(host)?.active;
        Some(Lease::new(
            &active.read().unwrap_or_else(PoisonError::into_inner),
        ))
    }

    /// Move a site to the application on `port`, or leave it where it was.
    pub async fn switch(
        &self,
        host: &str,
        port: u16,
        checks: &impl Checks,
        drain_limit: Duration,
    ) -> Outcome {
        let Some(site) = self.sites.get(host) else {
            return Outcome::Rejected(format!("{host} is not a configured site"));
        };
        let Ok(_switching) = site.switching.try_lock() else {
            return Outcome::Rejected(format!("{host} is already switching"));
        };
        let current = site.active();
        if current.port == port {
            return Outcome::Rejected(format!("port {port} is already active"));
        }
        if let Err(reason) = checks.candidate(host, port).await {
            return Outcome::Rejected(reason);
        }

        let candidate = Release::new(port);
        site.publish(&candidate);
        if let Err(reason) = checks.route(host).await {
            site.publish(&current);
            return Outcome::RolledBack {
                outstanding: candidate.drain(drain_limit).await,
                reason,
            };
        }
        Outcome::Switched {
            outstanding: current.drain(drain_limit).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use super::*;

    const HOST: &str = "example.com";
    const LIMIT: Duration = Duration::from_millis(20);

    struct Fixed {
        candidate: Result<(), String>,
        route: Result<(), String>,
    }

    impl Checks for Fixed {
        fn candidate(&self, _: &str, _: u16) -> impl Future<Output = Result<(), String>> {
            ready(self.candidate.clone())
        }

        fn route(&self, _: &str) -> impl Future<Output = Result<(), String>> {
            ready(self.route.clone())
        }
    }

    fn releases() -> Releases {
        let input = "[[sites]]\nhost = 'example.com'\nport = 8001";
        Releases::new(&Config::parse(input).unwrap())
    }

    fn port(releases: &Releases) -> u16 {
        releases.lease(HOST).unwrap().release().port
    }

    #[tokio::test]
    async fn requests_keep_the_release_they_started_with() {
        let releases = releases();
        let healthy = Fixed {
            candidate: Ok(()),
            route: Ok(()),
        };
        let request = releases.lease(HOST).unwrap();
        let outcome = releases.switch(HOST, 8101, &healthy, LIMIT).await;
        assert_eq!(outcome, Outcome::Switched { outstanding: 1 });
        assert_eq!(request.release().port, 8001);
        assert_eq!(port(&releases), 8101);
    }

    #[tokio::test]
    async fn drain_ends_when_the_last_request_does() {
        let releases = releases();
        let request = releases.lease(HOST).unwrap();
        let old = Arc::clone(&request.0);
        let (outstanding, ()) = tokio::join!(old.drain(Duration::from_secs(5)), async {
            tokio::task::yield_now().await;
            drop(request);
        });
        assert_eq!(outstanding, 0);
    }

    #[tokio::test]
    async fn a_failed_check_keeps_or_restores_the_old_release() {
        let releases = releases();
        let failed = || Err("unhealthy".to_owned());
        let unhealthy = Fixed {
            candidate: failed(),
            route: Ok(()),
        };
        assert_eq!(
            releases.switch(HOST, 8101, &unhealthy, LIMIT).await,
            Outcome::Rejected("unhealthy".into())
        );
        let broken = Fixed {
            candidate: Ok(()),
            route: failed(),
        };
        assert_eq!(
            releases.switch(HOST, 8101, &broken, LIMIT).await,
            Outcome::RolledBack {
                outstanding: 0,
                reason: "unhealthy".into()
            }
        );
        assert_eq!(port(&releases), 8001);
    }
}
