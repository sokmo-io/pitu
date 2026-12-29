//! The part of RFC 8555 that Pitu needs: an account, signed requests and
//! orders with HTTP-01, with RFC 9773 for the time to renew.

use std::collections::HashMap;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use http::header::{self, HeaderName, HeaderValue};
use http::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};

use super::challenges::valid_token;
use super::encoding::base64url;
use super::http::{Address, Answer, Http};
use super::schedule::{DAY, HOUR, MINUTE};
use crate::dates::rfc3339;

const NONCE: HeaderName = HeaderName::from_static("replay-nonce");
const PROBLEM: &str = "urn:ietf:params:acme:error:";
/// How often Pitu sends a request again after its nonce was refused.
const NONCE_TRIES: usize = 6;
/// How long to wait for one step of an order. The next attempt continues it.
const STEP_LIMIT: Duration = Duration::from_secs(5 * 60);
/// The longest part of a message from the issuer that Pitu repeats.
const MOST_TEXT: usize = 300;

/// Why a certificate could not be had.
#[derive(Debug, Clone, Default)]
pub(super) struct Failure {
    /// For people. It never contains a key, a token or a control character.
    pub why: String,
    /// The last part of the problem type of the issuer, or nothing.
    pub kind: String,
    /// The issuer wants no other attempt for this many seconds.
    pub wait: Option<u64>,
    /// Names that the issuer refused, if others may work without them.
    pub names: Vec<String>,
    /// The order cannot be continued.
    pub over: bool,
}

impl Failure {
    pub(super) fn new(why: impl Into<String>) -> Self {
        Self {
            why: clean(&why.into()),
            ..Self::default()
        }
    }

    pub(super) fn over(why: impl Into<String>) -> Self {
        Self {
            over: true,
            ..Self::new(why)
        }
    }
}

/// Keep text from outside on one line of a log.
pub(super) fn clean(text: &str) -> String {
    let plain = |c: char| {
        if c.is_ascii_graphic() || c == ' ' {
            c
        } else {
            '?'
        }
    };
    text.chars().take(MOST_TEXT).map(plain).collect()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Directory {
    new_nonce: String,
    new_account: String,
    new_order: String,
    renewal_info: Option<String>,
    #[serde(default)]
    meta: Meta,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Meta {
    external_account_required: bool,
    profiles: Option<HashMap<String, Value>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Problem {
    #[serde(rename = "type")]
    kind: String,
    detail: String,
    subproblems: Vec<Subproblem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Subproblem {
    detail: String,
    identifier: Option<Identifier>,
}

#[derive(Debug, Deserialize)]
struct Identifier {
    value: String,
}

/// The states of an order and of what belongs to it. RFC 8555, section 7.1.6.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Status {
    Pending,
    Ready,
    Processing,
    Valid,
    #[serde(other)]
    Over,
}

#[derive(Debug, Deserialize)]
pub(super) struct Order {
    pub status: Status,
    #[serde(default)]
    authorizations: Vec<String>,
    #[serde(default)]
    finalize: String,
    certificate: Option<String>,
    error: Option<Problem>,
}

#[derive(Debug, Deserialize)]
struct Authorization {
    status: Status,
    identifier: Identifier,
    #[serde(default)]
    challenges: Vec<Offer>,
}

#[derive(Debug, Deserialize)]
struct Offer {
    #[serde(rename = "type")]
    kind: String,
    url: String,
    status: Status,
    #[serde(default)]
    token: String,
    error: Option<Problem>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewalInfo {
    suggested_window: Window,
}

#[derive(Debug, Deserialize)]
struct Window {
    start: String,
    end: String,
}

/// The key of an account, and its address once the issuer knows it.
#[derive(Debug)]
pub(super) struct Account {
    pub key: EcdsaKeyPair,
    pub url: Option<String>,
}

impl Account {
    pub(super) fn new(key: &[u8], url: Option<String>) -> Result<Self, Failure> {
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, key)
            .map_err(|_| Failure::new("The key of the account cannot be used"))?;
        Ok(Self { key, url })
    }

    /// RFC 7518, section 6.2. The public key is 4, x and y.
    fn jwk(&self) -> (String, String) {
        let point = self.key.public_key().as_ref();
        let (x, y) = point[1..].split_at(32);
        (base64url(x), base64url(y))
    }

    /// The answer to a challenge, RFC 8555, section 8.1.
    fn authorization(&self, token: &str) -> String {
        let (x, y) = self.jwk();
        // RFC 7638 fixes the order of the keys and allows no space.
        let jwk = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
        let thumbprint = digest(&SHA256, jwk.as_bytes());
        format!("{token}.{}", base64url(thumbprint.as_ref()))
    }
}

/// A conversation with one issuer.
pub(super) struct Client {
    http: Http,
    directory: Directory,
    nonce: Option<String>,
}

impl Client {
    /// Read the directory of the issuer.
    pub(super) async fn open(http: Http, directory: &str) -> Result<Self, Failure> {
        let (http, answer) = http.open(&Address::parse(directory)?).await?;
        Ok(Self {
            directory: read(&answer)?,
            http,
            nonce: None,
        })
    }

    /// Check a profile against those that the issuer offers.
    pub(super) fn check_profile(&self, profile: Option<&str>) -> Result<(), Failure> {
        let offered = self.directory.meta.profiles.as_ref();
        match profile {
            Some(name) if !offered.is_some_and(|offered| offered.contains_key(name)) => {
                let mut names: Vec<_> = offered.into_iter().flat_map(HashMap::keys).collect();
                names.sort();
                let names = names.into_iter().take(10).cloned().collect::<Vec<_>>();
                let names = if names.is_empty() {
                    "none".to_owned()
                } else {
                    names.join(", ")
                };
                let why = format!("The issuer has no profile {name}. It offers: {names}");
                Err(Failure::new(why))
            }
            _ => Ok(()),
        }
    }

    /// Register the key of an account that has no address yet, or find the
    /// account with this key. Returns its address, and whether it was there before. Then
    /// the issuer can have kept another email address.
    pub(super) async fn register(
        &mut self,
        account: &Account,
        email: Option<&str>,
    ) -> Result<(String, bool), Failure> {
        if self.directory.meta.external_account_required {
            let why = "This issuer needs an account from its own website, which Pitu cannot use";
            return Err(Failure::new(why));
        }
        let mut content = json!({ "termsOfServiceAgreed": true });
        if let Some(email) = email {
            content["contact"] = json!([format!("mailto:{email}")]);
        }
        let address = Address::parse(&self.directory.new_account)?;
        let answer = self.post(account, &address, &content.to_string()).await?;
        // RFC 8555, section 7.3.1. A new account has 201.
        Ok((location(&answer)?, answer.status == StatusCode::OK))
    }

    /// Tell the issuer a new address for messages.
    pub(super) async fn change_email(
        &mut self,
        account: &Account,
        email: Option<&str>,
    ) -> Result<(), Failure> {
        let Some(url) = &account.url else {
            return Ok(());
        };
        let contact: Vec<_> = email
            .map(|email| format!("mailto:{email}"))
            .into_iter()
            .collect();
        let content = json!({ "contact": contact }).to_string();
        let address = Address::parse(url)?;
        self.post(account, &address, &content).await.map(drop)
    }

    /// Order a certificate for these names. Returns the address of the order.
    pub(super) async fn order(
        &mut self,
        account: &Account,
        names: &[String],
        profile: Option<&str>,
        replaces: Option<&str>,
    ) -> Result<String, Failure> {
        let names: Vec<_> = names
            .iter()
            .map(|name| json!({ "type": "dns", "value": name }))
            .collect();
        let mut content = json!({ "identifiers": names });
        if let Some(profile) = profile {
            content["profile"] = json!(profile);
        }
        // Only an issuer with renewal information knows this field.
        if let Some(replaces) = replaces.filter(|_| self.directory.renewal_info.is_some()) {
            content["replaces"] = json!(replaces);
        }
        let address = Address::parse(&self.directory.new_order)?;
        let answer = self.post(account, &address, &content.to_string()).await?;
        location(&answer)
    }

    /// Prove control of every name of an order. `answer` makes one answer
    /// available for as long as its result lives.
    pub(super) async fn prove<W>(
        &mut self,
        account: &Account,
        order: &Order,
        names: &[String],
        answer: impl Fn(&str, &str, &str) -> Option<W>,
    ) -> Result<(), Failure> {
        if order.authorizations.len() > names.len() {
            return Err(Failure::over(
                "The issuer asks for more names than Pitu ordered",
            ));
        }
        let mut waiting = Vec::new();
        let mut refused = Failure::default();
        for url in &order.authorizations {
            let address = Address::parse(url)?;
            let (part, _) = self.get::<Authorization>(account, &address).await?;
            let name = part.identifier.value.to_ascii_lowercase();
            if !names.contains(&name) {
                return Err(Failure::over(
                    "The issuer asks for a name that Pitu did not order",
                ));
            }
            if part.status == Status::Valid {
                continue;
            }
            let offer = part.challenges.iter().find(|offer| offer.kind == "http-01");
            let Some(offer) = offer.filter(|_| part.status == Status::Pending) else {
                refused.refuse(&name, part.challenges);
                continue;
            };
            let text = account.authorization(&offer.token);
            let ready = answer(&name, &offer.token, &text).filter(|_| valid_token(&offer.token));
            let ready = ready.ok_or_else(|| Failure::over("The issuer sent an invalid token"))?;
            if offer.status == Status::Pending {
                let address = Address::parse(&offer.url)?;
                self.post(account, &address, "{}").await?;
            }
            waiting.push((address, name, ready));
        }
        let start = Instant::now();
        for (address, name, ready) in waiting {
            loop {
                let (part, wait) = self.get::<Authorization>(account, &address).await?;
                match part.status {
                    Status::Valid => break,
                    Status::Pending | Status::Processing | Status::Ready => {
                        again(start, wait).await?;
                    }
                    Status::Over => {
                        refused.refuse(&name, part.challenges);
                        break;
                    }
                }
            }
            drop(ready);
        }
        if refused.names.is_empty() {
            Ok(())
        } else {
            refused.over = true;
            Err(refused)
        }
    }

    /// The state of an order. Returns an error for one that failed.
    pub(super) async fn state(
        &mut self,
        account: &Account,
        address: &Address,
    ) -> Result<Order, Failure> {
        self.state_and_wait(account, address).await.map(|all| all.0)
    }

    async fn state_and_wait(
        &mut self,
        account: &Account,
        address: &Address,
    ) -> Result<(Order, Option<u64>), Failure> {
        let (order, wait) = self.get::<Order>(account, address).await?;
        if order.status != Status::Over {
            return Ok((order, wait));
        }
        let problem = order.error.unwrap_or_default();
        let mut failure = problem.failure("The issuer refused the order");
        failure.over = true;
        Err(failure)
    }

    /// Send the certificate request, wait for the certificate and return the
    /// chain in PEM.
    pub(super) async fn finish(
        &mut self,
        account: &Account,
        address: &Address,
        request: &[u8],
    ) -> Result<Vec<u8>, Failure> {
        let start = Instant::now();
        let mut sent = false;
        loop {
            let (order, wait) = self.state_and_wait(account, address).await?;
            match order.status {
                Status::Ready if !sent => {
                    let finalize = Address::parse(&order.finalize)?;
                    let content = json!({ "csr": base64url(request) }).to_string();
                    self.post(account, &finalize, &content).await?;
                    sent = true;
                }
                Status::Valid => {
                    let url = order.certificate.unwrap_or_default();
                    let address = Address::parse(&url)?;
                    let answer = self.ask(account, &address, "", true).await?;
                    return Ok(answer.body.to_vec());
                }
                _ => again(start, wait).await?,
            }
        }
    }

    /// The window in which the issuer wants a certificate replaced, and when
    /// to ask again, in seconds from now. Nothing if it does not say.
    pub(super) async fn renewal(&self, id: &str) -> Result<Option<((u64, u64), u64)>, Failure> {
        let Some(base) = &self.directory.renewal_info else {
            return Ok(None);
        };
        let address = Address::parse(base)?.join(id)?;
        let answer = self.http.send(Method::GET, &address, None, None).await?;
        let info: RenewalInfo = read(&answer)?;
        let window = info.suggested_window;
        let window = rfc3339(&window.start).zip(rfc3339(&window.end));
        let window = window.filter(|(start, end)| start < end);
        let window = window.ok_or_else(|| Failure::new("The issuer sent no valid window"))?;
        let wait = answer.retry_after().unwrap_or(6 * HOUR);
        Ok(Some((window, wait.clamp(MINUTE, DAY))))
    }

    async fn get<T: DeserializeOwned>(
        &mut self,
        account: &Account,
        address: &Address,
    ) -> Result<(T, Option<u64>), Failure> {
        // RFC 8555, section 6.3: a POST without content reads.
        let answer = self.ask(account, address, "", false).await?;
        Ok((read(&answer)?, answer.retry_after()))
    }

    async fn post(
        &mut self,
        account: &Account,
        address: &Address,
        content: &str,
    ) -> Result<Answer, Failure> {
        self.ask(account, address, content, false).await
    }

    /// Send a signed request, with a new nonce for as long as they are refused.
    async fn ask(
        &mut self,
        account: &Account,
        address: &Address,
        content: &str,
        chain: bool,
    ) -> Result<Answer, Failure> {
        let mut tries = 1;
        loop {
            let nonce = match self.nonce.take() {
                Some(nonce) => nonce,
                None => self.new_nonce().await?,
            };
            let body = sign(account, address, &nonce, content)?;
            let kind = HeaderValue::from_static("application/jose+json");
            let body = Some((header::CONTENT_TYPE, kind, body));
            let accept = "application/pem-certificate-chain";
            let accept = chain.then(|| HeaderValue::from_static(accept));
            let answer = self.http.send(Method::POST, address, body, accept).await?;
            self.nonce = nonce_of(&answer);
            match check(&answer) {
                Ok(()) => return Ok(answer),
                Err(failure) if failure.kind == "badNonce" && tries < NONCE_TRIES => tries += 1,
                Err(failure) => return Err(failure),
            }
        }
    }

    async fn new_nonce(&mut self) -> Result<String, Failure> {
        let address = Address::parse(&self.directory.new_nonce)?;
        let answer = self.http.send(Method::HEAD, &address, None, None).await?;
        check(&answer)?;
        nonce_of(&answer).ok_or_else(|| Failure::new("The issuer sent no nonce"))
    }
}

impl Failure {
    fn refuse(&mut self, name: &str, challenges: Vec<Offer>) {
        let problem = challenges.into_iter().find_map(|offer| offer.error);
        let why = problem
            .unwrap_or_default()
            .failure("no reason was given")
            .why;
        let space = if self.why.is_empty() { "" } else { " " };
        self.why = clean(&format!("{}{space}{name}: {why}", self.why));
        self.names.push(name.to_owned());
    }
}

impl Problem {
    fn failure(self, default: &str) -> Failure {
        let mut why = if self.detail.is_empty() {
            default.to_owned()
        } else {
            self.detail
        };
        let mut names = Vec::new();
        for part in self.subproblems.into_iter().take(100) {
            if let Some(Identifier { value }) = part.identifier {
                for text in [" ", &value, ": ", &part.detail] {
                    why.push_str(text);
                }
                names.push(value.to_ascii_lowercase());
            }
        }
        let kind = self.kind.strip_prefix(PROBLEM).unwrap_or_default();
        Failure {
            kind: clean(kind),
            names,
            ..Failure::new(why)
        }
    }
}

fn check(answer: &Answer) -> Result<(), Failure> {
    if answer.status.is_success() {
        return Ok(());
    }
    // An error of a proxy in between is not JSON. The status says enough.
    let problem: Problem = serde_json::from_slice(&answer.body).unwrap_or_default();
    let status = answer.status;
    let mut failure = problem.failure(&format!("The issuer answered {status}"));
    let busy = [
        StatusCode::TOO_MANY_REQUESTS,
        StatusCode::SERVICE_UNAVAILABLE,
    ];
    if busy.contains(&status) {
        failure.wait = answer.retry_after();
    }
    failure.over = matches!(status, StatusCode::NOT_FOUND | StatusCode::FORBIDDEN);
    Err(failure)
}

fn read<T: DeserializeOwned>(answer: &Answer) -> Result<T, Failure> {
    check(answer)?;
    // The text of an error could quote the answer.
    serde_json::from_slice(&answer.body)
        .map_err(|_| Failure::new("The issuer sent an answer that Pitu does not understand"))
}

fn location(answer: &Answer) -> Result<String, Failure> {
    let url = answer.header(header::LOCATION).unwrap_or_default();
    Address::parse(url).map(|address| address.to_string())
}

fn nonce_of(answer: &Answer) -> Option<String> {
    let nonce = answer.header(NONCE)?;
    valid_token(nonce).then(|| nonce.to_owned())
}

/// Wait before looking at the same step again.
async fn again(start: Instant, wait: Option<u64>) -> Result<(), Failure> {
    if start.elapsed() > STEP_LIMIT {
        return Err(Failure::new("The issuer needs more time"));
    }
    sleep(Duration::from_secs(wait.unwrap_or(2).clamp(1, 30))).await;
    Ok(())
}

/// A JSON web signature, RFC 8555, section 6.2.
fn sign(
    account: &Account,
    address: &Address,
    nonce: &str,
    content: &str,
) -> Result<String, Failure> {
    let mut head = json!({ "alg": "ES256", "nonce": nonce, "url": address.to_string() });
    if let Some(url) = &account.url {
        head["kid"] = json!(url);
    } else {
        let (x, y) = account.jwk();
        head["jwk"] = json!({ "crv": "P-256", "kty": "EC", "x": x, "y": y });
    }
    let head = base64url(head.to_string().as_bytes());
    let content = base64url(content.as_bytes());
    let signature = account
        .key
        .sign(&SystemRandom::new(), format!("{head}.{content}").as_bytes())
        .map_err(|_| Failure::new("A request could not be signed"))?;
    let signature = base64url(signature.as_ref());
    Ok(json!({ "protected": head, "payload": content, "signature": signature }).to_string())
}

#[cfg(test)]
mod tests {
    use http::HeaderMap;
    use hyper::body::Bytes;

    use super::super::encoding::new_key;
    use super::*;

    fn answer(status: u16, body: &'static str) -> Answer {
        Answer {
            status: StatusCode::from_u16(status).unwrap(),
            headers: HeaderMap::new(),
            body: Bytes::from_static(body.as_bytes()),
        }
    }

    #[test]
    fn text_from_the_issuer_stays_on_one_short_line() {
        let long = Failure::new("a\nb\u{1b}[31m\u{202e}\u{e9}".to_owned() + &"x".repeat(1000));
        assert!(long.why.starts_with("a?b?[31m??x"));
        assert_eq!(long.why.len(), MOST_TEXT);
    }

    #[test]
    fn problems_name_the_reason_and_the_names() {
        let body = r#"{"type":"urn:ietf:params:acme:error:rejectedIdentifier",
            "detail":"No.","subproblems":[{"detail":"Bad.","identifier":
            {"type":"dns","value":"B.example.com"}},{"detail":"No name."}]}"#;
        let failure = check(&answer(400, body)).unwrap_err();
        assert_eq!(failure.kind, "rejectedIdentifier");
        assert_eq!(failure.why, "No. B.example.com: Bad.");
        assert_eq!(failure.names, ["b.example.com"]);
        for body in ["", "<html>", "[]", "{\"type\":1}", "null"] {
            let failure = check(&answer(502, body)).unwrap_err();
            assert_eq!(failure.why, "The issuer answered 502 Bad Gateway", "{body}");
            assert_eq!(failure.kind, "");
        }
    }

    #[test]
    fn unknown_states_and_wrong_answers_are_refused() {
        let order: Order = read(&answer(200, r#"{"status":"strange"}"#)).unwrap();
        assert_eq!(order.status, Status::Over);
        for body in ["", "{}", "[]", r#"{"status":1}"#, "{\"status\":\"valid\""] {
            assert!(read::<Order>(&answer(200, body)).is_err(), "{body}");
        }
    }

    #[test]
    fn requests_are_signed_with_the_key_or_the_account() {
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
        let address = Address::parse("https://acme.example.com/order").unwrap();
        let key = new_key().unwrap();
        for url in [None, Some("https://acme.example.com/account/1".to_owned())] {
            let account = Account::new(&key, url.clone()).unwrap();
            let text = sign(&account, &address, "abc", "{}").unwrap();
            let text: HashMap<String, String> = serde_json::from_str(&text).unwrap();
            assert_eq!(text["payload"], "e30");
            let input = format!("{}.{}", text["protected"], text["payload"]);
            let public = account.key.public_key().as_ref();
            let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, public);
            let signature = decode(&text["signature"]);
            public.verify(input.as_bytes(), &signature).unwrap();
            let head: Value = serde_json::from_slice(&decode(&text["protected"])).unwrap();
            assert_eq!(head["nonce"], "abc");
            assert_eq!(head["url"], "https://acme.example.com/order");
            assert_eq!(head["kid"].as_str(), url.as_deref());
            assert_eq!(head.get("jwk").is_some(), url.is_none());
        }
    }

    fn decode(text: &str) -> Vec<u8> {
        let alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let (mut bits, mut count, mut out) = (0_u32, 0, Vec::new());
        for c in text.chars() {
            bits = bits << 6 | u32::try_from(alphabet.find(c).unwrap()).unwrap();
            count += 6;
            if count >= 8 {
                count -= 8;
                out.push(u8::try_from(bits >> count & 0xff).unwrap());
            }
        }
        out
    }
}
