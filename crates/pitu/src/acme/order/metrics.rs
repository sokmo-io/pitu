use super::*;
use crate::acme::wanted;
use crate::certificates::Folder;
use crate::config::Config;
use crate::live::Live;
use crate::load::Load;
use crate::maintenance::test_folder;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const SITE: &str =
    "[[sites]]\nid='shop'\nhost='example.com'\naliases=['old.example.com']\nport=1\n";
const NOW: u64 = 1_767_225_600; // 1 January 2026

fn live(path: &Path, text: &str) -> Arc<Live> {
    let config = Config::parse(text).unwrap();
    let folder = Folder::new(path.to_owned()).unwrap();
    let (live, _) = Live::with_certificates(config, folder).unwrap();
    Arc::new(live.with_metrics(1))
}

fn supply(path: &Path, names: &[&str], until: &str) {
    let (leaf, key) = issue::issue_between(names, ["20250101000000Z", until]);
    let key_file = path.join("shop.key");
    fs::write(&key_file, key).unwrap();
    fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(path.join("shop.crt"), leaf).unwrap();
}

#[test]
fn metrics_supplied_and_earlier_leaves_follow_handshakes() {
    let folder = test_folder();
    let path = folder.path();
    supply(&path, &["old.example.com"], "20260101000001Z");
    let old = "[[sites]]\nid='shop'\nhost='old.example.com'\nport=1\n";
    let server = live(&path, old);
    let expiry = |at| server.certificate_metrics("shop", at).unwrap().expiry;
    assert_eq!(expiry(NOW), Some(NOW + 1));
    assert!(server.certificate_metrics("other", NOW).is_none());
    let config = path.join("next.toml");
    fs::write(&config, SITE).unwrap();
    server.reload(&config).unwrap();
    supply(&path, &["example.com"], "20260101000009Z");
    server.replace("shop", NOW, || Ok::<_, ()>(true)).unwrap();
    assert_eq!(server.current().certificates().earlier("shop").len(), 1);
    assert_eq!(expiry(NOW + 1), Some(NOW + 1));
    assert_eq!(expiry(NOW + 2), Some(NOW + 9));
    // A current leaf is still offered after its validity ends.
    assert_eq!(expiry(NOW + 10), Some(NOW + 9));
    assert_eq!(expiry(NOW), Some(NOW + 1));
    assert_eq!(
        server
            .certificate_metrics("shop", NOW)
            .unwrap()
            .last_failure,
        None
    );
    let totals = server.server_metrics(&Load::new(1), None).unwrap();
    assert_eq!((totals.reload_success, totals.reload_failure), (0, 0));
}

#[test]
fn metrics_an_unknown_leaf_end_hides_the_expiry() {
    let folder = test_folder();
    let path = folder.path();
    let storage = path.join("orders");
    let text = format!("[acme]\nstorage={storage:?}\n{SITE}");
    let server = live(&path, &text);
    let store = Store::open(&storage).unwrap();
    store.prepare_earlier().unwrap();
    let current = crate::acme::certificate_file(&storage, "shop");
    let earlier = crate::acme::earlier_file(&storage, "shop");
    let put = |file: &Path, name, until| {
        let (leaf, key) = issue::issue_between(&[name], ["20250101000000Z", until]);
        fs::write(file, key + &leaf).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    };
    // A malformed date still permits reading the names and key.
    put(&current, "example.com", "20260230000000Z");
    put(&earlier, "old.example.com", "20260101000009Z");
    let refresh = || {
        server.replace("shop", NOW, || Ok::<_, ()>(true)).unwrap();
        assert_eq!(server.current().certificates().earlier("shop").len(), 1);
        server.certificate_metrics("shop", NOW).unwrap().expiry
    };
    assert_eq!(refresh(), None);
    put(&current, "example.com", "20260101000004Z");
    assert_eq!(refresh(), Some(NOW + 4));
    let totals = server.server_metrics(&Load::new(1), None).unwrap();
    assert_eq!((totals.reload_success, totals.reload_failure), (0, 0));
}

fn job(server: &Arc<Live>, path: &Path) -> Job {
    let (revision, dates) = server.for_orders();
    let acme = revision.config().acme.clone().unwrap();
    let mut state = State::default();
    state.want(&wanted(&revision.config().sites[0]));
    let ca = path.join("ca.pem");
    fs::write(&ca, issue::issue(&issue::KINDS[0], &["example.com"]).1).unwrap();
    Job {
        shared: Arc::new(Shared {
            live: Arc::clone(server),
            clock: Arc::default(),
            report: Box::new(|_| {}),
            registering: tokio::sync::Mutex::default(),
            hold_until: std::sync::atomic::AtomicU64::new(0),
        }),
        store: Store::open(&acme.storage).unwrap(),
        http: Http::new(Some(&ca)).unwrap(),
        before: Vec::new(),
        acme,
        id: "shop".into(),
        state,
        current: None,
        failure: dates.and_then(|dates| dates.failure("shop")),
        is_stopped: false,
    }
}

#[test]
fn metrics_settlement_follows_only_consecutive_automatic_names_and_issuer() {
    let folder = test_folder();
    let path = folder.path();
    let text = format!(
        "[acme]\nstorage='{}/orders'\ndirectory='https://ca.example.com/'\n{SITE}",
        path.display()
    );
    let server = live(&path, &text);
    let failure = || {
        server
            .certificate_metrics("shop", NOW)
            .unwrap()
            .last_failure
    };
    let file = path.join("next.toml");
    let reload = |config: &str| {
        fs::write(&file, config).unwrap();
        server.reload(&file).unwrap();
    };
    let mut order = job(&server, &path);
    assert_eq!(failure(), None);
    assert_eq!(
        server.certificate_metrics("shop", NOW).unwrap().expiry,
        None
    );
    order.settle(Err(Failure::new("refused")), 0);
    assert_eq!(failure(), Some(0));
    order.state.refuse(Refused {
        names: vec!["old.example.com".into()],
        why: vec!["unavailable".into()],
        ..Default::default()
    });
    let issued = Some(Life {
        from: NOW,
        until: NOW + DAY,
    });
    order.settle(Ok(issued), 10);
    assert_eq!(failure(), Some(10));
    order.settle(Ok(None), 11);
    assert_eq!(failure(), Some(11));
    order.state.refuse(Refused::default());
    order.settle(Ok(issued), 12);
    reload(&text.replace("port=1", "port=2"));
    assert_eq!(failure(), Some(11));
    assert_eq!(
        live(&path, &text)
            .certificate_metrics("shop", NOW)
            .unwrap()
            .last_failure,
        None
    );
    for changed in [
        text.replace("old.example.com", "new.example.com"),
        text.replace("ca.example.com", "other.example.com"),
        text.replace("/orders", "/another"),
        "[[sites]]\nhost='other.example.com'\nport=2\n".to_owned(),
    ] {
        let mut stale = job(&server, &path);
        stale.settle(Err(Failure::new("current")), 20);
        assert_eq!(failure(), Some(20));
        reload(&changed);
        stale.settle(Err(Failure::new("too late")), 21);
        assert!(
            server
                .certificate_metrics("shop", NOW)
                .is_none_or(|dates| dates.last_failure.is_none())
        );
        reload(&text);
        stale.settle(Err(Failure::new("still too late")), 22);
        assert_eq!(failure(), None);
    }
    let mut old = job(&server, &path);
    supply(&path, &["example.com"], "20260101000009Z");
    reload(&text);
    old.settle(Err(Failure::new("now supplied")), 30);
    assert_eq!(failure(), None);
}

#[test]
fn metrics_a_round_dates_a_refused_job_and_one_that_panics() {
    use crate::acme::{Busy, Rounds};

    let folder = test_folder();
    let path = folder.path();
    let ca = path.join("ca.pem");
    fs::write(&ca, issue::issue(&issue::KINDS[0], &["example.com"]).1).unwrap();
    let text = format!(
        "[acme]
storage='{}/orders'
directory='https://127.0.0.1:1/'
directory_ca={ca:?}
{SITE}",
        path.display()
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for panics in [false, true] {
        let server = live(&path, &text);
        let order = job(&server, &path);
        let date = || {
            server
                .certificate_metrics("shop", NOW)
                .unwrap()
                .last_failure
        };
        runtime.block_on(async {
            let mut rounds = Rounds::new(Arc::clone(&order.shared));
            if panics {
                rounds.folder.clone_from(&order.acme.storage);
                let stop = rounds
                    .jobs
                    .spawn(async { panic!("a mistake for this test") });
                let busy = Busy {
                    id: "shop".into(),
                    acme: order.acme.clone(),
                    failure: order.failure.clone(),
                    stop,
                };
                rounds.busy.insert(busy.stop.id(), busy);
            } else {
                assert!(rounds.round().is_ok());
            }
            assert_eq!(date(), None);
            let done = rounds.jobs.join_next_with_id().await.unwrap();
            rounds.finished(done);
        });
        assert!(date().is_some(), "{panics}");
    }
}
