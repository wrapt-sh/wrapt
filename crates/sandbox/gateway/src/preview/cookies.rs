//! Host-bound eight-hour HMAC cookies, with a fresh process key and constant-time MAC checks.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::time::Instant;
use wrapt_console_api::preview::PreviewHost;
use wrapt_core::id::UserId;

pub(super) const NAME: &str = "__wrapt_preview";
const LIFETIME: u64 = 8 * 60 * 60;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Session {
    pub user: UserId,
    pub handle: String,
    pub thread: String,
    pub port: u16,
    pub exp: u64,
}
pub(super) struct Cookies {
    key: [u8; 32],
    started: Instant,
    epoch: u64,
}
impl Cookies {
    pub fn new() -> Result<Self, String> {
        let mut key = [0; 32];
        getrandom::fill(&mut key).map_err(|_| "cannot generate preview cookie key")?;
        Ok(Self {
            key,
            started: Instant::now(),
            epoch: u64::try_from(crate::now().as_second()).map_err(|_| "invalid cookie clock")?,
        })
    }
    fn now(&self) -> u64 {
        self.epoch.saturating_add(self.started.elapsed().as_secs())
    }
    pub fn issue(&self, user: UserId, handle: String, host: &PreviewHost) -> Option<String> {
        let session = Session {
            user,
            handle,
            thread: host.thread_key.clone(),
            port: host.port,
            exp: self.now() + LIFETIME,
        };
        let data = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&session).ok()?);
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).ok()?;
        mac.update(data.as_bytes());
        Some(format!(
            "{data}.{}",
            URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
        ))
    }
    pub fn verify(&self, token: &str, host: &PreviewHost) -> Option<Session> {
        let (data, signature) = token.split_once('.')?;
        let signature = URL_SAFE_NO_PAD.decode(signature).ok()?;
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).ok()?;
        mac.update(data.as_bytes());
        // RustCrypto's verify_slice compares the complete SHA-256 MAC in constant time.
        mac.verify_slice(&signature).ok()?;
        let session: Session = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(data).ok()?).ok()?;
        (session.exp > self.now() && session.thread == host.thread_key && session.port == host.port)
            .then_some(session)
    }
}
