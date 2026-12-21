//! Who may see the page. There is no password here: Laravel signs a link for
//! an admin (`Support\RunnerLink`, bsfg spec/writer-runner.md), and this
//! program swaps it for a cookie of its own.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::Mutex;

/// How long a login lasts. The admin role is not read again meanwhile, only
/// by Laravel on each change; so a working day, not a month.
pub const SESSION_SECONDS: i64 = 12 * 3600;

/// `__Host-`: the browser refuses it without Secure and Path=/, and no other
/// subdomain can set it for us.
pub const COOKIE: &str = "__Host-writer";

/// Signed in front of a session's payload, so a link is never a valid cookie
/// (5 minutes would become unlimited reuse) and a cookie never a valid link.
const SESSION: &str = "session:";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct User {
    pub uid: i64,
    pub name: String,
    pub exp: i64,
}

fn mac(secret: &str, purpose: &str, payload: &str) -> Hmac<Sha256> {
    let mut m = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes any key length");
    m.update(purpose.as_bytes());
    m.update(payload.as_bytes());
    m
}

/// `payload.signature` → the user, when the signature is ours and the time is
/// not up. The signature is compared in constant time, before the payload is
/// decoded.
fn open(secret: &str, purpose: &str, token: &str, now: i64) -> Option<User> {
    let (payload, sig) = token.split_once('.')?;
    mac(secret, purpose, payload).verify_slice(&hex::decode(sig).ok()?).ok()?;
    let user: User = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload).ok()?).ok()?;
    (user.exp > now).then_some(user)
}

pub fn read_link(secret: &str, token: &str, now: i64) -> Option<User> {
    open(secret, "", token, now)
}

pub fn read_session(secret: &str, cookie: &str, now: i64) -> Option<User> {
    open(secret, SESSION, cookie, now)
}

/// The cookie's value for a user who came in through a link.
pub fn session(secret: &str, user: &User, now: i64) -> String {
    let user = User { exp: now + SESSION_SECONDS, ..user.clone() };
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&user).expect("a user is JSON"));
    let sig = hex::encode(mac(secret, SESSION, &payload).finalize().into_bytes());
    format!("{payload}.{sig}")
}

/// Links already used. A link travels in a URL, so it ends up in Apache's and
/// Cloudflare's logs; once used it must be worth nothing.
///
/// In memory, not Redis: one process serves a site, and a login then needs
/// nothing but this program. What a restart forgets is at most a link used in
/// the five minutes before it.
#[derive(Default)]
pub struct UsedLinks(Mutex<HashMap<String, i64>>);

impl UsedLinks {
    /// True the first time only. Expired links are forgotten: `read_link`
    /// refuses those anyway.
    pub fn claim(&self, token: &str, exp: i64, now: i64) -> bool {
        // The signature as decoded: hex in the other letter case is the same link.
        let sig = token.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
        let mut used = self.0.lock().unwrap_or_else(|e| e.into_inner());
        used.retain(|_, e| *e > now);
        used.insert(sig, exp).is_none()
    }
}
