//! Pending desktop logins and the authorize URL. Memory only. No Tauri types.

use std::collections::HashMap;

use url::Url;

use crate::origin::{Origin, is_safe_path};
use crate::pkce::{EntropyError, Secret, new_binding, new_state, new_verifier, s256};

/// How long a pending login waits for its deep link.
pub const PENDING_TTL_SECS: u64 = 300;
/// The redirect URI the shell registers with a server that accepts it (see `version`).
pub const REDIRECT_URI: &str = "wrapt://auth";
/// The legacy redirect URI, sent to a server that does not list `wrapt://auth`.
pub const LEGACY_REDIRECT_URI: &str = "workplace://auth"; // legacy (ADR-0124): removed in WR3

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Purpose {
    /// A new sign-in: a ticket and a token.
    SignIn,
    /// A step-up of the window's session: a ticket only. `return_path` is where the server
    /// sends the window afterwards.
    StepUp { return_path: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum LoginError {
    #[error("unknown or already used sign-in")]
    Unknown,
    #[error("the sign-in took too long")]
    Expired,
    #[error("not a safe path")]
    InvalidPath,
    #[error("the system random source failed")]
    Entropy,
}

impl From<EntropyError> for LoginError {
    fn from(_: EntropyError) -> Self {
        Self::Entropy
    }
}

/// What starts a login.
#[derive(Debug)]
pub struct BeginRequest<'a> {
    pub instance_id: &'a str,
    pub origin: &'a Origin,
    pub purpose: Purpose,
    /// The window that initiates it and later redeems the ticket.
    pub window_label: &'a str,
    /// Where to land after a sign-in (a validated path, query and fragment), e.g. from a deep link.
    pub destination: Option<&'a str>,
    /// The `redirect_uri` to send: [`REDIRECT_URI`] or [`LEGACY_REDIRECT_URI`].
    pub redirect_uri: &'static str,
}

/// A started login: open `authorize_url` in the system browser.
#[derive(Debug)]
pub struct Begun {
    pub state: String,
    pub authorize_url: Url,
}

/// One pending login. `Debug` hides the verifier and the binding.
#[derive(Debug)]
pub struct Pending {
    pub instance_id: String,
    /// The `redirect_uri` of the authorize request: the token request repeats it.
    pub redirect_uri: &'static str,
    pub purpose: Purpose,
    pub window_label: String,
    pub destination: Option<String>,
    pub expires_at: u64,
    verifier: Secret,
    binding: Secret,
}

impl Pending {
    #[must_use]
    pub const fn verifier(&self) -> &Secret {
        &self.verifier
    }

    #[must_use]
    pub const fn binding(&self) -> &Secret {
        &self.binding
    }
}

/// The pending logins, keyed by `state`; at most one per instance.
#[derive(Debug, Default)]
pub struct PendingLogins {
    by_state: HashMap<String, Pending>,
}

impl PendingLogins {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.by_state.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_state.is_empty()
    }

    /// Records a new pending login (replacing the instance's earlier one) and builds the URL.
    ///
    /// # Errors
    /// [`LoginError::InvalidPath`] for an unsafe `return_path` or `destination`.
    pub fn begin(&mut self, req: &BeginRequest<'_>, now: u64) -> Result<Begun, LoginError> {
        if let Purpose::StepUp { return_path } = &req.purpose
            && !is_safe_path(return_path)
        {
            return Err(LoginError::InvalidPath);
        }
        if req.destination.is_some_and(|d| !is_safe_path(d)) {
            return Err(LoginError::InvalidPath);
        }
        let verifier = new_verifier()?;
        let binding = new_binding()?;
        let state = new_state()?;

        let mut url = Url::parse(req.origin.as_str()).map_err(|_| LoginError::InvalidPath)?;
        url.set_path("/auth/desktop/authorize");
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("state", &state)
                .append_pair("code_challenge", &s256(verifier.expose()))
                .append_pair("binding_hash", &s256(binding.expose()))
                .append_pair("redirect_uri", req.redirect_uri)
                .append_pair("response_type", "code")
                .append_pair("code_challenge_method", "S256");
            if let Purpose::StepUp { return_path } = &req.purpose {
                q.append_pair("step_up", "1")
                    .append_pair("return", return_path);
            }
        }

        self.by_state
            .retain(|_, p| p.instance_id != req.instance_id);
        self.by_state.insert(
            state.clone(),
            Pending {
                instance_id: req.instance_id.to_owned(),
                redirect_uri: req.redirect_uri,
                purpose: req.purpose.clone(),
                window_label: req.window_label.to_owned(),
                destination: req.destination.map(str::to_owned),
                expires_at: now + PENDING_TTL_SECS,
                verifier,
                binding,
            },
        );
        Ok(Begun {
            state,
            authorize_url: url,
        })
    }

    /// Drops every pending login of an instance (it was removed).
    pub fn drop_instance(&mut self, instance_id: &str) {
        self.by_state.retain(|_, p| p.instance_id != instance_id);
    }

    /// Removes and returns the pending login for `state` (single use).
    ///
    /// # Errors
    /// [`LoginError::Unknown`] for an unknown or used state; [`LoginError::Expired`] (and the
    /// record is dropped) after the time limit.
    pub fn take(&mut self, state: &str, now: u64) -> Result<Pending, LoginError> {
        let pending = self.by_state.remove(state).ok_or(LoginError::Unknown)?;
        if now > pending.expires_at {
            return Err(LoginError::Expired);
        }
        Ok(pending)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn origin() -> Origin {
        Origin::parse("https://acme.example").unwrap()
    }

    fn sign_in<'a>(id: &'a str, o: &'a Origin) -> BeginRequest<'a> {
        BeginRequest {
            instance_id: id,
            origin: o,
            purpose: Purpose::SignIn,
            window_label: "inst-1",
            destination: None,
            redirect_uri: REDIRECT_URI,
        }
    }

    fn params(u: &Url) -> Vec<(String, String)> {
        u.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    #[test]
    fn the_legacy_redirect_is_sent_and_remembered_for_the_token_request() {
        let o = origin();
        let mut t = PendingLogins::new();
        let mut req = sign_in("i1", &o);
        req.redirect_uri = LEGACY_REDIRECT_URI;
        let b = t.begin(&req, 1000).unwrap();
        let p: HashMap<_, _> = params(&b.authorize_url).into_iter().collect();
        assert_eq!(p["redirect_uri"], "workplace://auth"); // legacy (ADR-0124): removed in WR3
        assert_eq!(
            t.take(&b.state, 1001).unwrap().redirect_uri,
            LEGACY_REDIRECT_URI
        );
    }

    #[test]
    fn authorize_url_has_exactly_the_expected_parameters() {
        let o = origin();
        let mut t = PendingLogins::new();
        let b = t.begin(&sign_in("i1", &o), 1000).unwrap();
        assert_eq!(
            b.authorize_url.origin().ascii_serialization(),
            "https://acme.example"
        );
        assert_eq!(b.authorize_url.path(), "/auth/desktop/authorize");
        let p: HashMap<_, _> = params(&b.authorize_url).into_iter().collect();
        assert_eq!(params(&b.authorize_url).len(), 6);
        assert_eq!(p["response_type"], "code");
        assert_eq!(p["code_challenge_method"], "S256");
        assert_eq!(p["redirect_uri"], "wrapt://auth");
        assert_eq!(p["state"], b.state);
        let pending = t.take(&b.state, 1001).unwrap();
        assert_eq!(p["code_challenge"], s256(pending.verifier().expose()));
        assert_eq!(p["binding_hash"], s256(pending.binding().expose()));
        assert!(
            !b.authorize_url
                .as_str()
                .contains(pending.verifier().expose())
        );
        assert!(
            !b.authorize_url
                .as_str()
                .contains(pending.binding().expose())
        );
    }

    #[test]
    fn step_up_adds_step_up_and_return() {
        let o = origin();
        let mut t = PendingLogins::new();
        let mut req = sign_in("i1", &o);
        req.purpose = Purpose::StepUp {
            return_path: "/settings/tokens?x=1".to_owned(),
        };
        let b = t.begin(&req, 0).unwrap();
        let p: HashMap<_, _> = params(&b.authorize_url).into_iter().collect();
        assert_eq!(params(&b.authorize_url).len(), 8);
        assert_eq!(p["step_up"], "1");
        assert_eq!(p["return"], "/settings/tokens?x=1");
        let pending = t.take(&b.state, 1).unwrap();
        assert_eq!(
            pending.purpose,
            Purpose::StepUp {
                return_path: "/settings/tokens?x=1".to_owned()
            }
        );
    }

    #[test]
    fn step_up_return_must_be_a_safe_path() {
        let o = origin();
        let mut t = PendingLogins::new();
        for bad in ["//evil.example", "https://evil.example", "x", "/a/../b"] {
            let mut req = sign_in("i1", &o);
            req.purpose = Purpose::StepUp {
                return_path: bad.to_owned(),
            };
            assert!(
                matches!(t.begin(&req, 0), Err(LoginError::InvalidPath)),
                "{bad}"
            );
        }
    }

    #[test]
    fn destination_is_kept_and_validated() {
        let o = origin();
        let mut t = PendingLogins::new();
        let mut req = sign_in("i1", &o);
        req.destination = Some("/r/T-1?x=1#f");
        let b = t.begin(&req, 0).unwrap();
        assert_eq!(
            t.take(&b.state, 1).unwrap().destination.as_deref(),
            Some("/r/T-1?x=1#f")
        );
        req.destination = Some("//evil.example");
        assert!(matches!(t.begin(&req, 0), Err(LoginError::InvalidPath)));
    }

    #[test]
    fn a_pending_login_is_single_use() {
        let o = origin();
        let mut t = PendingLogins::new();
        let b = t.begin(&sign_in("i1", &o), 0).unwrap();
        assert!(t.take(&b.state, 1).is_ok());
        assert!(matches!(t.take(&b.state, 2), Err(LoginError::Unknown)));
    }

    #[test]
    fn unknown_state_is_refused() {
        let mut t = PendingLogins::new();
        assert!(matches!(t.take("nope", 0), Err(LoginError::Unknown)));
    }

    #[test]
    fn expires_after_five_minutes_and_is_removed() {
        let o = origin();
        let mut t = PendingLogins::new();
        let b = t.begin(&sign_in("i1", &o), 1000).unwrap();
        assert!(matches!(
            t.take(&b.state, 1000 + PENDING_TTL_SECS + 1),
            Err(LoginError::Expired)
        ));
        assert!(matches!(t.take(&b.state, 1001), Err(LoginError::Unknown)));
        let b = t.begin(&sign_in("i1", &o), 1000).unwrap();
        assert!(t.take(&b.state, 1000 + PENDING_TTL_SECS).is_ok());
    }

    #[test]
    fn a_second_begin_replaces_the_first_for_the_same_instance() {
        let o = origin();
        let mut t = PendingLogins::new();
        let a = t.begin(&sign_in("i1", &o), 0).unwrap();
        let other = t.begin(&sign_in("i2", &o), 0).unwrap();
        let b = t.begin(&sign_in("i1", &o), 0).unwrap();
        assert_eq!(t.len(), 2);
        assert!(matches!(t.take(&a.state, 1), Err(LoginError::Unknown)));
        assert!(t.take(&b.state, 1).is_ok());
        assert!(t.take(&other.state, 1).is_ok());
    }

    #[test]
    fn debug_of_a_pending_record_hides_the_secrets() {
        let o = origin();
        let mut t = PendingLogins::new();
        let b = t.begin(&sign_in("i1", &o), 0).unwrap();
        let p = t.take(&b.state, 1).unwrap();
        let dbg = format!("{p:?}");
        assert!(!dbg.contains(p.verifier().expose()));
        assert!(!dbg.contains(p.binding().expose()));
    }
}
