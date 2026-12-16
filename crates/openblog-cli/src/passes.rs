//! Signing in with a pass (ADR 0436).
//!
//! A pass is a short-lived, single-use note from another system the owner trusts (a client
//! portal, an intranet) saying "this person may come in". That system and this server share
//! one key; the pass is signed with it, so nobody without the key can make one, and no
//! password ever crosses between the two.
//!
//! A pass is three parts joined by dots: `v1`, the claims as base64url JSON, and an
//! HMAC-SHA256 of `v1.<claims>` as base64url. The claims:
//!
//! - `aud`: the host this pass is for, exactly as visitors type it (`studio.example.com`).
//! - `exp`: when it stops working, in seconds since 1970. At most two minutes ahead.
//! - `jti`: a random id. A pass is taken once; the same id is refused again.
//! - `sub`: the account to sign in as, a name this server would accept for a login.
//!
//! A second kind of pass (ADR 0437) is checked with the other system's public key instead of a
//! shared one: `v2.<kid>.<claims>.<signature>`, the same claims, signed with Ed25519 over
//! `v2.<kid>.<claims>`. The editor reads the public keys from a JSON Web Key Set the other system
//! publishes at `OPENBLOG_PASS_KEYS`, and holds nothing that could sign a pass.
//!
//! This module only decides whether a pass is good. Making the account and the session is
//! `admin::enter`'s job.

use std::collections::HashMap;
use std::io::Read;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;

/// The environment variable holding the key shared with the system that hands out passes.
/// Never in `openblog.json`: the project is committed, the key must not be.
pub const KEY_VARIABLE: &str = "OPENBLOG_PASS_KEY";

/// A key shorter than this is not used: passes stay off and the server says why at start.
pub const MIN_KEY_BYTES: usize = 32;

/// A pass may be good for at most this long after it is checked. One made to last longer is
/// refused, so a leaked pass is never useful for long whatever its maker intended.
pub const MAX_LIFETIME_SECS: u64 = 120;

/// How far behind this server's clock the maker's may run before its passes look expired.
const CLOCK_SLACK_SECS: u64 = 10;

/// The longest pass read at all. A real one is under 400 bytes.
pub const MAX_PASS_BYTES: usize = 1024;

/// The environment variable naming where the other system publishes its public keys (ADR 0437).
/// Beside the shared key, not in `openblog.json`: it decides who may come in.
pub const KEYS_VARIABLE: &str = "OPENBLOG_PASS_KEYS";

/// A key set is read again for an unknown key at most this often, so made-up key names can't make
/// the editor ask over and over.
const REFETCH_SECS: u64 = 60;

/// The most of a key set read, and the most keys kept from it.
const MAX_KEY_SET_BYTES: u64 = 64 * 1024;
const MAX_KEYS: usize = 20;

/// How long reading the key set may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);

/// What a good pass says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    /// The account to sign in as.
    pub user: String,
    /// Its random id, to refuse it a second time.
    pub id: String,
    /// When it stops working, seconds since 1970.
    pub expires: u64,
}

/// Why a pass was refused. Every one is answered the same way to the person holding it; the
/// reason is only for the server's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not three dot-separated parts of the right kind, or too long.
    Malformed,
    /// Not signed with this server's key.
    Signature,
    /// Made for another host.
    Audience,
    /// Past its time.
    Expired,
    /// Made to last longer than a pass may.
    TooLong,
    /// Names an account this server would not accept.
    Name,
    /// Already used once.
    Used,
    /// A `v2` pass signed with a key this editor doesn't have, or the kind of pass it isn't set up for.
    UnknownKey,
}

impl Refusal {
    /// A word for the server's log.
    pub fn word(self) -> &'static str {
        match self {
            Refusal::Malformed => "malformed",
            Refusal::Signature => "bad signature",
            Refusal::Audience => "made for another host",
            Refusal::Expired => "expired",
            Refusal::TooLong => "lasts too long",
            Refusal::Name => "names an account that is not allowed",
            Refusal::Used => "already used",
            Refusal::UnknownKey => "signed with a key this editor doesn't know",
        }
    }
}

#[derive(Deserialize)]
struct Wire {
    aud: String,
    exp: u64,
    jti: String,
    sub: String,
}

/// The key from the environment, or `None` when it is unset or too short to use.
pub fn key_from(value: Option<String>) -> Option<Vec<u8>> {
    let key = value?.trim().as_bytes().to_vec();
    (key.len() >= MIN_KEY_BYTES).then_some(key)
}

/// The key this server was started with.
pub fn key() -> Option<Vec<u8>> {
    key_from(std::env::var(KEY_VARIABLE).ok())
}

/// The host a request was addressed to, as a pass names it: lower case, without a port.
pub fn host_of(header: &str) -> String {
    let host = header.trim().to_ascii_lowercase();
    match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            name.to_string()
        }
        _ => host,
    }
}

/// Checks everything about a pass that can be checked without remembering anything: its
/// shape, its signature, who it is for, its time and the account it names. `now` is seconds
/// since 1970. The signature is checked before the claims are read.
pub fn verify(key: &[u8], pass: &str, host: &str, now: u64) -> Result<Claims, Refusal> {
    if pass.len() > MAX_PASS_BYTES {
        return Err(Refusal::Malformed);
    }
    let mut parts = pass.split('.');
    let (Some("v1"), Some(claims), Some(signature), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::Malformed);
    };
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| Refusal::Malformed)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| Refusal::Signature)?;
    mac.update(b"v1.");
    mac.update(claims.as_bytes());
    // `verify_slice` compares in constant time.
    mac.verify_slice(&signature)
        .map_err(|_| Refusal::Signature)?;
    check_claims(claims, host, now)
}

/// What every kind of pass says, read only once its signature has been checked.
fn check_claims(claims: &str, host: &str, now: u64) -> Result<Claims, Refusal> {
    let bytes = URL_SAFE_NO_PAD
        .decode(claims)
        .map_err(|_| Refusal::Malformed)?;
    let wire: Wire = serde_json::from_slice(&bytes).map_err(|_| Refusal::Malformed)?;
    if host.is_empty() || host_of(&wire.aud) != host_of(host) {
        return Err(Refusal::Audience);
    }
    if wire.exp.saturating_add(CLOCK_SLACK_SECS) <= now {
        return Err(Refusal::Expired);
    }
    if wire.exp > now.saturating_add(MAX_LIFETIME_SECS + CLOCK_SLACK_SECS) {
        return Err(Refusal::TooLong);
    }
    let id_ok = (16..=128).contains(&wire.jti.len())
        && wire
            .jti
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !id_ok {
        return Err(Refusal::Malformed);
    }
    if !crate::auth::valid_username(&wire.sub) {
        return Err(Refusal::Name);
    }
    Ok(Claims {
        user: wire.sub,
        id: wire.jti,
        expires: wire.exp,
    })
}

/// A key's name, as a pass and a key set give it.
fn valid_kid(kid: &str) -> bool {
    (1..=64).contains(&kid.len())
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The public keys a `v2` pass is checked with, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeySet {
    keys: HashMap<String, [u8; 32]>,
}

#[derive(Deserialize)]
struct WireSet {
    keys: Vec<serde_json::Value>,
}

impl KeySet {
    /// The Ed25519 keys in a JSON Web Key Set. Any other kind of key is left out; a set with no
    /// Ed25519 key at all, or that isn't a key set, is refused.
    pub fn parse(bytes: &[u8]) -> Result<KeySet, String> {
        let wire: WireSet =
            serde_json::from_slice(bytes).map_err(|_| "it isn't a JSON Web Key Set".to_string())?;
        let mut keys = HashMap::new();
        for key in wire.keys.iter().take(MAX_KEYS) {
            let field = |name: &str| key.get(name).and_then(|value| value.as_str());
            if field("kty") != Some("OKP") || field("crv") != Some("Ed25519") {
                continue;
            }
            if field("alg").is_some_and(|alg| alg != "EdDSA")
                || field("use").is_some_and(|u| u != "sig")
            {
                continue;
            }
            let (Some(kid), Some(x)) = (field("kid"), field("x")) else {
                continue;
            };
            let Ok(public) = URL_SAFE_NO_PAD.decode(x) else {
                continue;
            };
            if let (true, Ok(public)) = (valid_kid(kid), <[u8; 32]>::try_from(public.as_slice())) {
                keys.insert(kid.to_string(), public);
            }
        }
        if keys.is_empty() {
            return Err("it has no Ed25519 key".to_string());
        }
        Ok(KeySet { keys })
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    fn has(&self, kid: &str) -> bool {
        self.keys.contains_key(kid)
    }
}

/// The key a `v2` pass names, or `None` when it isn't one.
fn kid_of(pass: &str) -> Option<&str> {
    let mut parts = pass.split('.');
    match (parts.next(), parts.next()) {
        (Some("v2"), Some(kid)) if valid_kid(kid) => Some(kid),
        _ => None,
    }
}

/// Checks a `v2` pass against a key set (ADR 0437): its shape, its Ed25519 signature with the key
/// it names, then the same claims as a `v1` pass.
pub fn verify_signed(keys: &KeySet, pass: &str, host: &str, now: u64) -> Result<Claims, Refusal> {
    if pass.len() > MAX_PASS_BYTES {
        return Err(Refusal::Malformed);
    }
    let mut parts = pass.split('.');
    let (Some("v2"), Some(kid), Some(claims), Some(signature), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(Refusal::Malformed);
    };
    if !valid_kid(kid) {
        return Err(Refusal::Malformed);
    }
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .map_err(|_| Refusal::Malformed)?;
    let public = keys.keys.get(kid).ok_or(Refusal::UnknownKey)?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public)
        .verify(format!("v2.{kid}.{claims}").as_bytes(), &signature)
        .map_err(|_| Refusal::Signature)?;
    check_claims(claims, host, now)
}

/// Reads a key set's address. `None` for nothing set, an error for one that can't be used.
pub fn keys_url_from(value: Option<String>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let typed = value.trim();
    if typed.is_empty() {
        return Ok(None);
    }
    let parsed = url::Url::parse(typed).map_err(|_| format!("{KEYS_VARIABLE} isn't an address"))?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || typed.len() > 500
    {
        return Err(format!(
            "{KEYS_VARIABLE} must be an https:// address with no user name, password or #"
        ));
    }
    Ok(Some(parsed.to_string()))
}

/// Reads a key set from its address.
pub type Fetch = Box<dyn Fn(&str) -> Result<Vec<u8>, String> + Send + Sync>;

/// The other system's public keys, read from its address when the editor starts, and again when
/// a pass names a key it doesn't have, at most once a minute (ADR 0437).
pub struct PublicKeys {
    url: String,
    fetch: Fetch,
    state: Mutex<KeysState>,
}

#[derive(Default)]
struct KeysState {
    set: KeySet,
    /// When it was last asked, seconds since 1970.
    asked: Option<u64>,
}

impl PublicKeys {
    pub fn new(url: String, fetch: Fetch) -> PublicKeys {
        PublicKeys {
            url,
            fetch,
            state: Mutex::new(KeysState::default()),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Reads the key set now. Keys already read stay when it can't be: the reason is answered,
    /// for the log.
    pub fn refresh(&self, now: u64) -> Result<usize, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_locked(&mut state, now)
    }

    fn refresh_locked(&self, state: &mut KeysState, now: u64) -> Result<usize, String> {
        state.asked = Some(now);
        let set = (self.fetch)(&self.url).and_then(|bytes| KeySet::parse(&bytes))?;
        state.set = set;
        Ok(state.set.len())
    }

    /// Checks a `v2` pass, reading the key set again first when the pass names a key it doesn't
    /// have and it wasn't read in the last minute.
    pub fn verify(&self, pass: &str, host: &str, now: u64) -> Result<Claims, Refusal> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(kid) = kid_of(pass) {
            let recent = state
                .asked
                .is_some_and(|asked| now < asked.saturating_add(REFETCH_SECS));
            if !state.set.has(kid) && !recent {
                if let Err(why) = self.refresh_locked(&mut state, now) {
                    eprintln!("admin: couldn't read the pass keys at {}: {why}", self.url);
                }
            }
        }
        verify_signed(&state.set, pass, host, now)
    }
}

/// Reads a key set from the public internet: https, no redirects, five seconds, 64 KB at most.
pub fn fetch_keys(url: &str) -> Result<Vec<u8>, String> {
    let config = ureq::config::Config::builder()
        .timeout_global(Some(FETCH_TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .proxy(None)
        .build();
    let agent = crate::safe_http::public_agent(config, crate::safe_http::PublicResolver::default());
    let mut response = agent
        .get(url)
        .header("Accept", "application/json")
        .call()
        .map_err(|_| "it couldn't be reached".to_string())?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(format!("it answered {status}"));
    }
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_KEY_SET_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "it couldn't be read".to_string())?;
    if bytes.len() as u64 > MAX_KEY_SET_BYTES {
        return Err("it is too large to be a key set".to_string());
    }
    Ok(bytes)
}

/// This server's public keys, when `OPENBLOG_PASS_KEYS` names a usable address. Read once at
/// the first ask; `serve` asks at start.
pub fn public_keys() -> Option<&'static PublicKeys> {
    static KEYS: OnceLock<Option<PublicKeys>> = OnceLock::new();
    KEYS.get_or_init(|| {
        keys_url_from(std::env::var(KEYS_VARIABLE).ok())
            .ok()
            .flatten()
            .map(|url| PublicKeys::new(url, Box::new(fetch_keys)))
    })
    .as_ref()
}

/// The passes already taken, kept until each would have expired anyway.
#[derive(Default)]
pub struct Taken {
    until: HashMap<String, u64>,
}

/// More than this many unexpired passes at once is not a person signing in.
const MAX_REMEMBERED: usize = 10_000;

impl Taken {
    /// Marks a pass taken. `false` when it was taken before, or when so many are being
    /// remembered that this one cannot be: refusing is the safe answer to both.
    pub fn take(&mut self, claims: &Claims, now: u64) -> bool {
        self.until
            .retain(|_, expires| expires.saturating_add(CLOCK_SLACK_SECS) > now);
        if self.until.contains_key(&claims.id) || self.until.len() >= MAX_REMEMBERED {
            return false;
        }
        self.until.insert(claims.id.clone(), claims.expires);
        true
    }
}

/// The one record of taken passes for this server. A restart forgets it, and a pass lives at
/// most two minutes, so the most a restart could allow is a second use inside that time.
pub fn taken() -> &'static Mutex<Taken> {
    static TAKEN: OnceLock<Mutex<Taken>> = OnceLock::new();
    TAKEN.get_or_init(|| Mutex::new(Taken::default()))
}

/// Held while a pass account is looked up and made, so two first visits by the same person
/// can't both add it.
pub fn accounts() -> &'static Mutex<()> {
    static ACCOUNTS: OnceLock<Mutex<()>> = OnceLock::new();
    ACCOUNTS.get_or_init(|| Mutex::new(()))
}

/// Makes a pass, for tests: in real use the other system does, in its own language.
#[cfg(test)]
pub fn sign(key: &[u8], host: &str, user: &str, id: &str, expires: u64) -> String {
    let claims = URL_SAFE_NO_PAD.encode(
        serde_json::json!({ "aud": host, "exp": expires, "jti": id, "sub": user }).to_string(),
    );
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(b"v1.");
    mac.update(claims.as_bytes());
    format!(
        "v1.{claims}.{}",
        URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
    )
}

/// Makes a `v2` pass, for tests: in real use the other system does, with its private key.
#[cfg(test)]
pub fn sign_v2(
    key: &ring::signature::Ed25519KeyPair,
    kid: &str,
    host: &str,
    user: &str,
    id: &str,
    expires: u64,
) -> String {
    let claims = URL_SAFE_NO_PAD.encode(
        serde_json::json!({ "aud": host, "exp": expires, "jti": id, "sub": user }).to_string(),
    );
    let signature = key.sign(format!("v2.{kid}.{claims}").as_bytes());
    format!(
        "v2.{kid}.{claims}.{}",
        URL_SAFE_NO_PAD.encode(signature.as_ref())
    )
}

/// A key pair and the key set that publishes its public half, for tests.
#[cfg(test)]
pub fn test_key(seed: u8, kid: &str) -> (ring::signature::Ed25519KeyPair, Vec<u8>) {
    use ring::signature::KeyPair;
    let pair = ring::signature::Ed25519KeyPair::from_seed_unchecked(&[seed; 32])
        .expect("a 32-byte seed is a key");
    let set = serde_json::json!({ "keys": [{
        "kty": "OKP", "crv": "Ed25519", "alg": "EdDSA", "use": "sig", "kid": kid,
        "x": URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()),
    }] });
    (pair, set.to_string().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"0123456789abcdef0123456789abcdef-test-key";
    const NOW: u64 = 1_800_000_000;
    const ID: &str = "0123456789abcdef0123";

    fn good() -> String {
        sign(KEY, "studio.example.com", "dale-elk", ID, NOW + 60)
    }

    #[test]
    fn a_good_pass_names_its_account() {
        let claims = verify(KEY, &good(), "studio.example.com", NOW).unwrap();
        assert_eq!(claims.user, "dale-elk");
        assert_eq!(claims.id, ID);
        // The host is compared without its port or its case.
        assert!(verify(KEY, &good(), "Studio.Example.com:8080", NOW).is_ok());
    }

    #[test]
    fn a_pass_signed_with_another_key_or_changed_after_signing_is_refused() {
        let other = b"another-key-another-key-another-key-0000";
        assert_eq!(
            verify(other, &good(), "studio.example.com", NOW),
            Err(Refusal::Signature)
        );
        // The same signature on different claims.
        let pass = good();
        let signature = pass.rsplit('.').next().unwrap();
        let forged_claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "aud": "studio.example.com", "exp": NOW + 60, "jti": ID, "sub": "mikey" })
                .to_string(),
        );
        assert_eq!(
            verify(
                KEY,
                &format!("v1.{forged_claims}.{signature}"),
                "studio.example.com",
                NOW
            ),
            Err(Refusal::Signature)
        );
    }

    #[test]
    fn a_pass_is_for_one_host_and_a_short_time() {
        assert_eq!(
            verify(KEY, &good(), "other.example.com", NOW),
            Err(Refusal::Audience)
        );
        assert_eq!(verify(KEY, &good(), "", NOW), Err(Refusal::Audience));
        assert_eq!(
            verify(KEY, &good(), "studio.example.com", NOW + 71),
            Err(Refusal::Expired)
        );
        assert!(
            verify(KEY, &good(), "studio.example.com", NOW + 65).is_ok(),
            "a few seconds of clock difference are allowed"
        );
        let long = sign(KEY, "studio.example.com", "dale-elk", ID, NOW + 3600);
        assert_eq!(
            verify(KEY, &long, "studio.example.com", NOW),
            Err(Refusal::TooLong)
        );
    }

    #[test]
    fn a_pass_that_is_not_a_pass_is_refused() {
        for pass in [
            "",
            "v1",
            "v1.abc",
            "v2.abc.def",
            "v1.abc.def.ghi",
            "v1.***.***",
        ] {
            assert_eq!(
                verify(KEY, pass, "studio.example.com", NOW),
                Err(Refusal::Malformed),
                "{pass}"
            );
        }
        assert_eq!(
            verify(
                KEY,
                &"a".repeat(MAX_PASS_BYTES + 1),
                "studio.example.com",
                NOW
            ),
            Err(Refusal::Malformed)
        );
        let short_id = sign(KEY, "studio.example.com", "dale-elk", "short", NOW + 60);
        assert_eq!(
            verify(KEY, &short_id, "studio.example.com", NOW),
            Err(Refusal::Malformed)
        );
    }

    #[test]
    fn a_pass_names_only_an_account_a_login_could_have() {
        for name in ["", "Dale Elk", "../etc", "a".repeat(40).as_str()] {
            let pass = sign(KEY, "studio.example.com", name, ID, NOW + 60);
            assert_eq!(
                verify(KEY, &pass, "studio.example.com", NOW),
                Err(Refusal::Name),
                "{name}"
            );
        }
    }

    #[test]
    fn a_pass_is_taken_once() {
        let claims = verify(KEY, &good(), "studio.example.com", NOW).unwrap();
        let mut taken = Taken::default();
        assert!(taken.take(&claims, NOW));
        assert!(!taken.take(&claims, NOW + 1));
        // Once it would have expired anyway it is forgotten; `verify` refuses it by then.
        assert!(taken.take(&claims, NOW + 600));
    }

    #[test]
    fn a_key_too_short_to_trust_is_not_used() {
        assert!(key_from(None).is_none());
        assert!(key_from(Some("short".into())).is_none());
        assert!(key_from(Some("x".repeat(MIN_KEY_BYTES))).is_some());
    }

    fn signed(seed: u8, kid: &str) -> (KeySet, String) {
        let (pair, set) = test_key(seed, kid);
        let pass = sign_v2(&pair, kid, "studio.example.com", "dale-elk", ID, NOW + 60);
        (KeySet::parse(&set).unwrap(), pass)
    }

    #[test]
    fn a_v2_pass_is_checked_with_the_public_key_it_names() {
        let (keys, pass) = signed(7, "hq-1");
        let claims = verify_signed(&keys, &pass, "studio.example.com", NOW).unwrap();
        assert_eq!(claims.user, "dale-elk");
        assert_eq!(claims.id, ID);
        // The same rules as a v1 pass: one host, a short time.
        assert_eq!(
            verify_signed(&keys, &pass, "other.example.com", NOW),
            Err(Refusal::Audience)
        );
        assert_eq!(
            verify_signed(&keys, &pass, "studio.example.com", NOW + 71),
            Err(Refusal::Expired)
        );
    }

    #[test]
    fn a_v2_pass_signed_with_another_key_or_changed_is_refused() {
        let (keys, _) = signed(7, "hq-1");
        // Another system's key, published under the same name.
        let (other, _) = test_key(8, "hq-1");
        let forged = sign_v2(
            &other,
            "hq-1",
            "studio.example.com",
            "dale-elk",
            ID,
            NOW + 60,
        );
        assert_eq!(
            verify_signed(&keys, &forged, "studio.example.com", NOW),
            Err(Refusal::Signature)
        );
        // A key the set doesn't have.
        let (stranger, _) = test_key(9, "hq-2");
        let unknown = sign_v2(
            &stranger,
            "hq-2",
            "studio.example.com",
            "dale-elk",
            ID,
            NOW + 60,
        );
        assert_eq!(
            verify_signed(&keys, &unknown, "studio.example.com", NOW),
            Err(Refusal::UnknownKey)
        );
        // A good signature moved to other claims, or to another key's name.
        let (_, pass) = signed(7, "hq-1");
        let parts: Vec<&str> = pass.split('.').collect();
        let other_claims = URL_SAFE_NO_PAD.encode(
            serde_json::json!({ "aud": "studio.example.com", "exp": NOW + 60, "jti": ID, "sub": "mikey" }).to_string(),
        );
        let moved = format!("v2.hq-1.{other_claims}.{}", parts[3]);
        assert_eq!(
            verify_signed(&keys, &moved, "studio.example.com", NOW),
            Err(Refusal::Signature)
        );
        // A v1 pass is not a v2 pass, whatever it carries.
        assert_eq!(
            verify_signed(&keys, &good(), "studio.example.com", NOW),
            Err(Refusal::Malformed)
        );
        for bad in [
            "v2",
            "v2.hq-1.abc",
            "v2.hq-1.abc.def.ghi",
            "v2.bad kid.abc.def",
            "v2..abc.def",
        ] {
            assert_eq!(
                verify_signed(&keys, bad, "studio.example.com", NOW),
                Err(Refusal::Malformed),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_key_set_keeps_only_ed25519_signing_keys() {
        let (pair, _) = test_key(7, "hq-1");
        use ring::signature::KeyPair;
        let x = URL_SAFE_NO_PAD.encode(pair.public_key().as_ref());
        let set = serde_json::json!({ "keys": [
            { "kty": "OKP", "crv": "Ed25519", "kid": "plain", "x": x },
            { "kty": "OKP", "crv": "X25519", "kid": "exchange", "x": x },
            { "kty": "RSA", "kid": "rsa", "n": "abc", "e": "AQAB" },
            { "kty": "OKP", "crv": "Ed25519", "kid": "for-encrypting", "use": "enc", "x": x },
            { "kty": "OKP", "crv": "Ed25519", "kid": "other-alg", "alg": "ES256", "x": x },
            { "kty": "OKP", "crv": "Ed25519", "kid": "short", "x": "AAAA" },
            { "kty": "OKP", "crv": "Ed25519", "kid": "bad name!", "x": x },
            { "kty": "OKP", "crv": "Ed25519", "x": x },
        ] });
        let keys = KeySet::parse(set.to_string().as_bytes()).unwrap();
        assert_eq!(keys.len(), 1);
        assert!(keys.has("plain"));
        assert!(KeySet::parse(b"{\"keys\":[]}").is_err());
        assert!(KeySet::parse(b"not json").is_err());
        assert!(KeySet::parse(b"[]").is_err());
    }

    #[test]
    fn the_key_set_address_is_https_and_nothing_else() {
        assert_eq!(keys_url_from(None), Ok(None));
        assert_eq!(keys_url_from(Some("  ".into())), Ok(None));
        assert_eq!(
            keys_url_from(Some(
                " https://hq.example.com/.well-known/keys.json ".into()
            )),
            Ok(Some("https://hq.example.com/.well-known/keys.json".into()))
        );
        for bad in [
            "http://hq.example.com/keys.json",
            "https://user:pw@hq.example.com/k",
            "https://hq.example.com/k#x",
            "file:///etc/passwd",
            "hq.example.com/keys.json",
        ] {
            assert!(keys_url_from(Some(bad.into())).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_key_set_is_read_again_for_an_unknown_key_at_most_once_a_minute() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let (first, first_set) = test_key(7, "hq-1");
        let (second, second_set) = test_key(8, "hq-2");
        let serving = Arc::new(Mutex::new(first_set));
        let asked = Arc::new(AtomicUsize::new(0));
        let (serve, count) = (serving.clone(), asked.clone());
        let keys = PublicKeys::new(
            "https://hq.example.com/keys.json".into(),
            Box::new(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
                Ok(serve.lock().unwrap().clone())
            }),
        );
        assert_eq!(keys.refresh(NOW), Ok(1));
        let pass = |pair: &ring::signature::Ed25519KeyPair, kid: &str, id: &str| {
            sign_v2(pair, kid, "studio.example.com", "dale-elk", id, NOW + 120)
        };
        assert!(keys
            .verify(
                &pass(&first, "hq-1", "first-pass-00000001"),
                "studio.example.com",
                NOW + 10
            )
            .is_ok());
        // The other system moves to a new key. Inside the minute, the set isn't asked again.
        *serving.lock().unwrap() = second_set;
        assert_eq!(
            keys.verify(
                &pass(&second, "hq-2", "second-pass-0000001"),
                "studio.example.com",
                NOW + 30
            ),
            Err(Refusal::UnknownKey)
        );
        assert_eq!(asked.load(Ordering::SeqCst), 1);
        // After it, a pass with the new key reads the set again and works on the first try.
        assert!(keys
            .verify(
                &pass(&second, "hq-2", "second-pass-0000002"),
                "studio.example.com",
                NOW + 61
            )
            .is_ok());
        assert_eq!(asked.load(Ordering::SeqCst), 2);
        // A known key never asks.
        assert!(keys
            .verify(
                &pass(&second, "hq-2", "second-pass-0000003"),
                "studio.example.com",
                NOW + 200 - 120
            )
            .is_ok());
        assert_eq!(asked.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn keys_already_read_still_work_when_the_set_cant_be_read() {
        let (pair, set) = test_key(7, "hq-1");
        let up = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = up.clone();
        let keys = PublicKeys::new(
            "https://hq.example.com/keys.json".into(),
            Box::new(move |_| {
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    Ok(set.clone())
                } else {
                    Err("it couldn't be reached".into())
                }
            }),
        );
        assert_eq!(keys.refresh(NOW), Ok(1));
        up.store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            keys.refresh(NOW + 100),
            Err("it couldn't be reached".into())
        );
        let pass = sign_v2(
            &pair,
            "hq-1",
            "studio.example.com",
            "dale-elk",
            ID,
            NOW + 160,
        );
        assert!(keys.verify(&pass, "studio.example.com", NOW + 110).is_ok());
    }
}
