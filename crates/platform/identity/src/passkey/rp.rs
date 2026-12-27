//! The relying party (OS6h plan P4): `rp_id` is the host of `identity.public_origin` and the one
//! allowed origin is its origin (scheme, host, port). No subdomains, no other ports. An origin a
//! browser cannot use for WebAuthn leaves the method off.

use std::time::Duration;

use url::{Host, Url};
use webauthn_rs::prelude::{Webauthn, WebauthnBuilder};

use super::PasskeyError;

/// How long a ceremony may take: the WebAuthn timeout and the lifetime of the stored challenge.
pub const CEREMONY_TIMEOUT: Duration = Duration::from_secs(300);

/// The service name a browser shows beside a passkey when no instance name is given.
pub const DEFAULT_RP_NAME: &str = "Wrapt";

/// Whether a browser can use `origin` for WebAuthn: `https` with a domain name, or any scheme on the
/// host `localhost`. IP addresses are never valid relying-party ids.
#[must_use]
pub fn is_usable_origin(origin: &Url) -> bool {
    let Some(Host::Domain(host)) = origin.host() else {
        return false;
    };
    match origin.scheme() {
        "https" => true,
        "http" => host == "localhost",
        _ => false,
    }
}

/// The relying party of an instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelyingParty {
    /// The relying-party id: the host of the public origin.
    pub id: String,
    /// The one origin responses are accepted from.
    pub origin: Url,
}

impl RelyingParty {
    /// The relying party of `public_origin`, or `None` when a browser cannot use it for WebAuthn.
    #[must_use]
    pub fn from_origin(public_origin: &Url) -> Option<Self> {
        if !is_usable_origin(public_origin) {
            return None;
        }
        let Host::Domain(host) = public_origin.host()? else {
            return None;
        };
        // Keep scheme, host and port; drop any path (the configuration allows none anyway).
        let mut origin = public_origin.clone();
        origin.set_path("/");
        origin.set_query(None);
        origin.set_fragment(None);
        Some(Self {
            id: host.to_owned(),
            origin,
        })
    }

    /// The `webauthn-rs` handle for this relying party, naming the service `rp_name` and asking
    /// authenticators to time out with the stored challenge.
    ///
    /// # Errors
    /// [`PasskeyError::Unsupported`] when the library refuses the id and origin.
    pub fn webauthn(&self, rp_name: &str) -> Result<Webauthn, PasskeyError> {
        WebauthnBuilder::new(&self.id, &self.origin)
            .map_err(|_| PasskeyError::Unsupported)?
            .rp_name(rp_name)
            .timeout(CEREMONY_TIMEOUT)
            .build()
            .map_err(|_| PasskeyError::Unsupported)
    }
}
