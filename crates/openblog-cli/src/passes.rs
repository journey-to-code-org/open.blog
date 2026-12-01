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
//! This module only decides whether a pass is good. Making the account and the session is
//! `admin::enter`'s job.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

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
}
