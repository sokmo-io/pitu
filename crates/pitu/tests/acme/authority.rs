//! A small issuer that checks every request and can break every promise.

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, UNIX_EPOCH};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use pitu::acme::Clock;
use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{RootCertStore, ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Value, json};

use crate::issue::{KINDS, issue, issue_for};
use crate::secure::Client;
use crate::support::{Socket, Wire, header};

type Secured = StreamOwned<ServerConnection, TcpStream>;

impl Socket for Secured {
    fn tcp(&self) -> &TcpStream {
        &self.sock
    }
}

/// What the issuer does wrong.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each one is a fault of its own"
)]
pub struct Faults {
    /// Refuse this many good nonces.
    pub nonces: u32,
    /// These names fail their check.
    pub names: HashSet<String>,
    /// Refuse orders and name a time to wait.
    pub busy: Option<u64>,
    /// Refuse orders for one of `names`, say which one it is, and name a time to wait.
    pub limited: Option<u64>,
    /// Never finish a check.
    pub hold: bool,
    /// Do not wait for Pitu to come back before a check.
    pub eager: bool,
    /// Close every connection.
    pub down: bool,
    /// Send this instead of every answer, with status 200.
    pub nonsense: Option<&'static str>,
    /// Replace every token.
    pub token: Option<&'static str>,
    /// Issue certificates for this name only.
    pub other_name: Option<&'static str>,
    /// Refuse an order that says what it replaces.
    pub replaced: bool,
    /// Keep the contact of every account.
    pub contact: bool,
    /// Forget all accounts.
    pub forget: bool,
    /// Block the next save after the issuer has accepted the order.
    pub block_save: Option<PathBuf>,
    /// Never answer a request for a new order.
    pub silent: bool,
    /// The address of this order does not work any more.
    pub lost: Option<usize>,
    /// Every certificate is valid between these two times.
    pub dates: Option<[u64; 2]>,
    /// Stop here.
    pub stop: Option<Stop>,
    /// These come in their place with the next order, except the first one. So a test
    /// does not have to be faster than Pitu.
    pub next: Option<Box<Faults>>,
}

/// After which request the issuer does nothing more.
#[derive(Clone, Copy, PartialEq)]
pub enum Stop {
    /// After the answer to this one.
    Answered(usize),
    /// Before the answer to this one. The issuer did what it asks for.
    Unanswered(usize),
}

pub struct Order {
    pub names: Vec<String>,
    pub replaces: Option<String>,
    pub profile: Option<String>,
    checks: Vec<Check>,
    certificate: Option<String>,
}

#[derive(Clone)]
struct Check {
    /// Pitu said that it is ready.
    asked: bool,
    /// Pitu looked at the result since then.
    seen: bool,
    result: &'static str,
}

#[derive(Default)]
pub struct State {
    pub faults: Faults,
    /// The time to renew that the issuer suggests.
    pub window: Option<(u64, u64)>,
    /// Paths of all requests.
    pub requests: Vec<String>,
    pub orders: Vec<Order>,
    /// The key and the contact of each account.
    pub accounts: Vec<(Value, Value)>,
    /// The issuer stopped, and Pitu waits for it.
    pub has_stopped: bool,
    /// Connections of Pitu that are open.
    pub open: usize,
    nonces: HashSet<String>,
    count: u32,
    /// Where Pitu answers plain HTTP.
    pitu: Option<SocketAddr>,
}

pub struct Authority {
    pub state: Arc<Mutex<State>>,
    /// Trusts the certificates that it issues.
    pub client: Client,
    pub file: PathBuf,
    pub url: String,
}

struct Server {
    state: Arc<Mutex<State>>,
    clock: Arc<Clock>,
    key: Vec<u8>,
    base: String,
}

/// Six days.
pub const LIFETIME: u64 = 6 * 86_400;

type Answer = (u16, Vec<(&'static str, String)>, String);

impl Order {
    /// Whether the next look at a check ends it, before Pitu can answer.
    pub fn is_checked_soon(&self) -> bool {
        let mut checks = self.checks.iter();
        checks.any(|check| check.seen && check.result == "pending")
    }

    /// Whether a name failed its check.
    pub fn is_refused(&self) -> bool {
        self.checks.iter().any(|check| check.result == "invalid")
    }
}

impl Authority {
    pub fn start(test: &str, clock: &Arc<Clock>) -> Self {
        let (der, certificate, key) = issue(&KINDS[0], &["localhost"]);
        let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}-authority.pem"));
        std::fs::write(&file, certificate).unwrap();
        let der = CertificateDer::from(der);
        let mut roots = RootCertStore::empty();
        roots.add(der.clone()).unwrap();
        let private = || PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der], private())
            .unwrap();
        let config = Arc::new(config);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let base = format!(
            "https://localhost:{}",
            listener.local_addr().unwrap().port()
        );
        let state = Arc::new(Mutex::new(State::default()));
        let server = Arc::new(Server {
            state: Arc::clone(&state),
            clock: Arc::clone(clock),
            key: private().secret_der().to_vec(),
            base: base.clone(),
        });
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (server, config) = (Arc::clone(&server), Arc::clone(&config));
                thread::spawn(move || {
                    server.state.lock().unwrap().open += 1;
                    server.connection(stream.unwrap(), config);
                    server.state.lock().unwrap().open -= 1;
                });
            }
        });
        Self {
            state,
            client: Client {
                roots: Arc::new(roots),
                ..Client::default()
            },
            file,
            url: format!("{base}/dir"),
        }
    }

    pub fn check_at(&self, pitu: SocketAddr) {
        self.state.lock().unwrap().pitu = Some(pitu);
    }

    pub fn faults(&self, faults: Faults) {
        let mut state = self.state.lock().unwrap();
        state.faults = faults;
        state.has_stopped = false;
    }

    /// How many requests went to a path.
    pub fn count(&self, path: &str) -> usize {
        let state = self.state.lock().unwrap();
        state.requests.iter().filter(|seen| *seen == path).count()
    }

    pub fn orders<T>(&self, read: impl Fn(&Order) -> T) -> Vec<T> {
        self.state.lock().unwrap().orders.iter().map(read).collect()
    }
}

impl Server {
    fn connection(&self, stream: TcpStream, config: Arc<ServerConfig>) {
        if self.state.lock().unwrap().faults.down {
            return;
        }
        let session = ServerConnection::new(config).unwrap();
        let mut wire = Wire::new(Secured::new(session, stream));
        let Some(head) = wire.head() else { return };
        let Ok(body) = wire.body(&head) else { return };
        let mut state = self.state.lock().unwrap();
        let is_order = head.starts_with("POST /order ");
        if is_order && !state.orders.is_empty() {
            if let Some(next) = state.faults.next.take() {
                state.faults = *next;
            }
        }
        if state.faults.silent && is_order {
            state.requests.push("/order".to_owned());
            drop(state);
            // Until Pitu closes the connection.
            let _ = wire.head();
            return;
        }
        let (stop, number) = (state.faults.stop, state.requests.len());
        let is_last = stop == Some(Stop::Unanswered(number + 1));
        let is_over = [Stop::Answered(number), Stop::Unanswered(number)].map(Some);
        let is_over = is_over.contains(&stop);
        state.has_stopped |= is_over;
        drop(state);
        let answer = (!is_over).then(|| self.answer(&head, &body));
        self.state.lock().unwrap().has_stopped |= is_last;
        let Some((code, headers, body)) = answer.filter(|_| !is_last) else {
            // Until Pitu closes the connection.
            let _ = wire.head();
            return;
        };
        let headers = headers.iter().fold(String::new(), |all, (name, value)| {
            all + name + ": " + value + "\r\n"
        });
        // Nothing may follow the head of an answer to HEAD.
        let shown = if head.starts_with("HEAD") { "" } else { &body };
        let length = body.len();
        let _ = wire.try_send(format!(
            "HTTP/1.1 {code} X\r\n{headers}Content-Length: {length}\r\n\r\n{shown}"
        ));
    }

    fn answer(&self, head: &str, body: &[u8]) -> Answer {
        let mut words = head.split(' ');
        let (method, path) = (words.next().unwrap(), words.next().unwrap());
        assert!(header(head, "user-agent").unwrap().starts_with("pitu/"));
        let mut state = self.state.lock().unwrap();
        state.requests.push(path.to_owned());
        if let Some(text) = state.faults.nonsense {
            return (200, Vec::new(), text.to_owned());
        }
        let mut answer = match (method, path) {
            ("GET", "/dir") => self.directory(),
            ("HEAD", "/nonce") => (200, Vec::new(), String::new()),
            ("GET", _) if path.starts_with("/ari/") => match state.window {
                Some(window) => {
                    let [start, end] = [window.0, window.1].map(rfc3339);
                    let window = json!({ "suggestedWindow": { "start": start, "end": end } });
                    let wait = vec![("Retry-After", "3600".to_owned())];
                    (200, wait, window.to_string())
                }
                None => (404, Vec::new(), String::new()),
            },
            ("POST", _) => {
                assert_eq!(header(head, "content-type"), Some("application/jose+json"));
                self.post(&mut state, path, body)
            }
            _ => panic!("{method} {path}"),
        };
        if path != "/dir" && !path.starts_with("/ari/") {
            state.count += 1;
            let nonce = format!("nonce-{}", state.count);
            state.nonces.insert(nonce.clone());
            answer.1.push(("Replay-Nonce", nonce));
        }
        answer
    }

    fn directory(&self) -> Answer {
        let base = &self.base;
        let directory = json!({
            "newNonce": format!("{base}/nonce"),
            "newAccount": format!("{base}/account"),
            "newOrder": format!("{base}/order"),
            "renewalInfo": format!("{base}/ari"),
            "meta": { "profiles": { "shortlived": "Six days" } },
        });
        (200, Vec::new(), directory.to_string())
    }

    fn post(&self, state: &mut State, path: &str, body: &[u8]) -> Answer {
        let body: HashMap<String, String> = serde_json::from_slice(body).unwrap();
        let head: Value = serde_json::from_slice(&decode(&body["protected"])).unwrap();
        assert_eq!(head["alg"], "ES256");
        assert_eq!(head["url"], format!("{}{path}", self.base));
        let nonce = head["nonce"].as_str().unwrap();
        assert!(state.nonces.remove(nonce), "{nonce} was used before");
        if state.faults.nonces > 0 {
            state.faults.nonces -= 1;
            return problem(400, "badNonce", "Take another one.");
        }
        if state.faults.forget {
            state.faults.forget = false;
            state.accounts.clear();
        }
        let key = if path == "/account" {
            assert_eq!(head.get("kid"), None);
            head["jwk"].clone()
        } else {
            assert_eq!(head.get("jwk"), None);
            let known = head["kid"].as_str().unwrap().rsplit('/').next().unwrap();
            let known: usize = known.parse().unwrap();
            let Some((key, _)) = state.accounts.get(known) else {
                return problem(400, "accountDoesNotExist", "Who are you?");
            };
            key.clone()
        };
        let [x, y] = ["x", "y"].map(|name| decode(key[name].as_str().unwrap()));
        let public = [&[4], &x[..], &y].concat();
        let signed = format!("{}.{}", body["protected"], body["payload"]);
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public)
            .verify(signed.as_bytes(), &decode(&body["signature"]))
            .unwrap();
        let content = decode(&body["payload"]);
        let content: Value = serde_json::from_slice(&content).unwrap_or_default();
        self.act(state, path, &key, &content)
    }

    fn act(&self, state: &mut State, path: &str, key: &Value, content: &Value) -> Answer {
        let base = &self.base;
        let parts: Vec<_> = path.split('/').skip(1).collect();
        let number = |at: usize| parts[at].parse::<usize>().unwrap();
        match parts[0] {
            "account" if parts.len() == 1 => {
                assert_eq!(content["termsOfServiceAgreed"], true);
                let known = state.accounts.iter().position(|(other, _)| other == key);
                let index = known.unwrap_or(state.accounts.len());
                if known.is_none() {
                    let account = (key.clone(), content["contact"].clone());
                    state.accounts.push(account);
                }
                let at = vec![("Location", format!("{base}/account/{index}"))];
                // The contact of an account that was there does not change.
                let status = if known.is_some() { 200 } else { 201 };
                (status, at, "{}".into())
            }
            "account" if state.faults.contact => problem(400, "invalidContact", "Not this one."),
            "account" => {
                state.accounts[number(1)].1 = content["contact"].clone();
                (200, Vec::new(), "{}".into())
            }
            "order" if parts.len() == 1 => self.new_order(state, content),
            "order" if state.faults.lost == Some(number(1)) => {
                problem(500, "serverInternal", "Try later.")
            }
            "order" => (200, Vec::new(), self.order(state, number(1)).to_string()),
            "authz" => {
                let (order, name) = (number(1), number(2));
                Self::check(state, order, name, key);
                let token = token(state, order, name);
                let order = &state.orders[order];
                let result = order.checks[name].result;
                let mut offer = json!({
                    "type": "http-01", "status": result, "token": token,
                    "url": format!("{base}/challenge/{}/{name}", number(1)),
                });
                if result == "invalid" {
                    let detail = "Nobody\nanswers.";
                    offer["error"] = json!({ "type": "x", "detail": detail });
                }
                let answer = json!({
                    "status": result,
                    "identifier": { "type": "dns", "value": order.names[name] },
                    "challenges": [{ "type": "dns-01", "status": "pending", "url": base }, offer],
                });
                let wait = vec![("Retry-After", "1".to_owned())];
                (200, wait, answer.to_string())
            }
            "challenge" => {
                assert_eq!(*content, json!({}));
                state.orders[number(1)].checks[number(2)].asked = true;
                (200, Vec::new(), "{}".into())
            }
            "finalize" => {
                let request = decode(content["csr"].as_str().unwrap());
                let mut wanted = state.orders[number(1)].names.clone();
                wanted.sort();
                if names(&request) != wanted {
                    return problem(400, "badCSR", "It has other names than the order.");
                }
                self.issue(state, number(1), &request);
                (200, Vec::new(), self.order(state, number(1)).to_string())
            }
            "cert" => {
                let certificate = state.orders[number(1)].certificate.clone();
                (200, Vec::new(), certificate.unwrap())
            }
            _ => panic!("{path}"),
        }
    }

    fn new_order(&self, state: &mut State, content: &Value) -> Answer {
        if let Some(wait) = state.faults.busy {
            let mut answer = problem(429, "rateLimited", "Too many orders.");
            answer.1.push(("Retry-After", wait.to_string()));
            return answer;
        }
        let text = |name: &str| content[name].as_str().map(str::to_owned);
        if state.faults.replaced && text("replaces").is_some() {
            return problem(409, "alreadyReplaced", "It has a successor.");
        }
        let names = content["identifiers"].as_array().unwrap();
        let names: Vec<_> = names
            .iter()
            .map(|name| name["value"].as_str().unwrap().to_owned())
            .collect();
        let bad = names.iter().find(|name| state.faults.names.contains(*name));
        if let (Some(wait), Some(name)) = (state.faults.limited, bad) {
            let body = json!({
                "type": "urn:ietf:params:acme:error:rateLimited",
                "detail": "Too many orders.",
                "subproblems": [{ "detail": "Later.", "identifier": { "type": "dns", "value": name } }],
            });
            let wait = vec![("Retry-After", wait.to_string())];
            return (429, wait, body.to_string());
        }
        state.orders.push(Order {
            checks: names
                .iter()
                .map(|_| Check {
                    asked: false,
                    seen: false,
                    result: "pending",
                })
                .collect(),
            names,
            replaces: text("replaces"),
            profile: text("profile"),
            certificate: None,
        });
        if let Some(path) = state.faults.block_save.take() {
            std::fs::create_dir(path).unwrap();
        }
        let index = state.orders.len() - 1;
        let at = vec![("Location", format!("{}/order/{index}", self.base))];
        (201, at, self.order(state, index).to_string())
    }

    fn order(&self, state: &State, index: usize) -> Value {
        let base = &self.base;
        let order = &state.orders[index];
        let all = |result| order.checks.iter().all(|check| check.result == result);
        let status = if order.checks.iter().any(|check| check.result == "invalid") {
            "invalid"
        } else if order.certificate.is_some() {
            "valid"
        } else if all("valid") {
            "ready"
        } else {
            "pending"
        };
        let parts = 0..order.names.len();
        let parts: Vec<_> = parts
            .map(|name| format!("{base}/authz/{index}/{name}"))
            .collect();
        json!({
            "status": status,
            "authorizations": parts,
            "finalize": format!("{base}/finalize/{index}"),
            "certificate": format!("{base}/cert/{index}"),
        })
    }

    /// Ask Pitu for the answer, if Pitu said that it is ready.
    fn check(state: &mut State, order: usize, name: usize, key: &Value) {
        let host = state.orders[order].names[name].clone();
        let check = &mut state.orders[order].checks[name];
        if !check.asked || state.faults.hold || check.result != "pending" {
            return;
        }
        if !check.seen && !state.faults.eager {
            check.seen = true;
            return;
        }
        let token = token(state, order, name);
        let [x, y] = ["x", "y"].map(|name| key[name].as_str().unwrap());
        let jwk = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let hash = digest(&SHA256, jwk.as_bytes());
        let expected = format!("{token}.{}", encode(hash.as_ref()));
        let path = format!("/.well-known/acme-challenge/{token}");
        let mut wire = Wire::open(state.pitu.unwrap());
        let answer = wire.ask(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        // A second visitor who guesses learns nothing.
        let wrong = wire.ask(format!("GET {path}x HTTP/1.1\r\nHost: {host}\r\n\r\n"));
        assert_ne!(wrong.1, expected);
        let good = answer == (200, expected) && !state.faults.names.contains(&host);
        state.orders[order].checks[name].result = if good { "valid" } else { "invalid" };
    }

    fn issue(&self, state: &mut State, index: usize, request: &[u8]) {
        // A bit string with an uncompressed point.
        let start = [0x03, 0x42, 0x00, 0x04];
        let at = request.windows(4).position(|part| part == start).unwrap() + 3;
        let public = &request[at..at + 65];
        let now = self.clock.now();
        let dates = state.faults.dates;
        let dates = dates.unwrap_or([now - 10, now - 10 + LIFETIME]);
        let dates = dates.map(|at| rfc3339(at).replace(['-', ':', 'T'], ""));
        let order = &state.orders[index];
        let mut names: Vec<_> = order.names.iter().map(String::as_str).collect();
        if let Some(other) = state.faults.other_name {
            names = vec![other];
        }
        let dates = [dates[0].as_str(), dates[1].as_str()];
        let serial = u8::try_from(index + 1).unwrap();
        let certificate = issue_for(&self.key, public, &names, dates, serial);
        state.orders[index].certificate = Some(certificate);
    }
}

/// The names in a request for a certificate, or in a certificate, in the order of the
/// alphabet. See RFC 5280, section 4.2.1.6.
fn names(der: &[u8]) -> Vec<String> {
    const OTHER_NAMES: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];
    const CRITICAL: &[u8] = &[0x01, 0x01, 0xff];
    let start = der.windows(OTHER_NAMES.len());
    let start = start.into_iter().position(|part| part == OTHER_NAMES);
    let rest = &der[start.expect("no names") + OTHER_NAMES.len()..];
    let rest = rest.strip_prefix(CRITICAL).unwrap_or(rest);
    let (extension, _) = value(0x04, rest);
    let (mut list, _) = value(0x30, extension);
    let mut names = Vec::new();
    while !list.is_empty() {
        let (name, rest) = value(0x82, list);
        names.push(String::from_utf8(name.to_vec()).unwrap());
        list = rest;
    }
    names.sort();
    names
}

/// The content of the first value, which must have this type, and what follows it.
fn value(kind: u8, der: &[u8]) -> (&[u8], &[u8]) {
    assert_eq!(der[0], kind);
    let (length, start) = match usize::from(der[1]) {
        length @ 0..128 => (length, 2),
        long => {
            let end = 2 + (long & 0x7f);
            let length = der[2..end].iter();
            (
                length.fold(0, |sum, &byte| sum << 8 | usize::from(byte)),
                end,
            )
        }
    };
    der[start..].split_at(length)
}

#[test]
fn a_name_is_not_found_inside_another_one() {
    let names_of = |names: &[&str]| self::names(&issue(&KINDS[0], names).0);
    assert_eq!(
        names_of(&["www.shop.example.com"]),
        ["www.shop.example.com"]
    );
    let many: Vec<_> = (100..120).map(|n| format!("shop{n}.example.com")).collect();
    let all: Vec<_> = many.iter().map(String::as_str).collect();
    assert_eq!(names_of(&all), many);
}

fn token(state: &State, order: usize, name: usize) -> String {
    let token = || format!("token-{order}-{name}");
    state.faults.token.map_or_else(token, str::to_owned)
}

fn problem(status: u16, kind: &str, detail: &str) -> Answer {
    let kind = format!("urn:ietf:params:acme:error:{kind}");
    let body = json!({ "type": kind, "detail": detail }).to_string();
    (status, Vec::new(), body)
}

/// A date such as `2026-12-28T10:00:00Z`.
fn rfc3339(seconds: u64) -> String {
    const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
    let date = httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_secs(seconds));
    let parts: Vec<_> = date.split(' ').collect();
    let month = MONTHS.find(parts[2]).unwrap() / 3 + 1;
    format!("{}-{month:02}-{}T{}Z", parts[3], parts[1], parts[4])
}

const LETTERS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn decode(text: &str) -> Vec<u8> {
    let (mut bits, mut count, mut out) = (0_u32, 0, Vec::new());
    for letter in text.chars() {
        bits = bits << 6 | u32::try_from(LETTERS.find(letter).unwrap()).unwrap();
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from(bits >> count & 0xff).unwrap());
        }
    }
    out
}

fn encode(bytes: &[u8]) -> String {
    let bit = |at: usize| bytes.get(at / 8).map_or(0, |byte| byte >> (7 - at % 8) & 1);
    let letters = (0..bytes.len() * 8).step_by(6).map(|start| {
        let index = (start..start + 6).fold(0, |sum, at| sum << 1 | bit(at));
        char::from(LETTERS.as_bytes()[usize::from(index)])
    });
    letters.collect()
}
