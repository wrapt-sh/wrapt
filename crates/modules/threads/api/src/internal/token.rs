//! The provider client token of a transition.

use std::fmt;

use super::state::Transition;

/// The longest client token the sandbox provider accepts (`[a-z0-9][a-z0-9-]{0,63}`).
pub const MAX_LEN: usize = 64;

/// Why a client token could not be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientTokenError {
    /// The sandbox id is empty or has characters outside `[a-z0-9-]`, or does not start with
    /// `[a-z0-9]`.
    #[error("the sandbox id does not fit the client token alphabet")]
    BadSandbox,
    /// The result would exceed 64 characters.
    #[error("the client token would be longer than 64 characters")]
    TooLong,
}

/// The idempotency token the control plane gives the sandbox provider for one transition:
/// `<sandbox>-g<generation>-<transition>-a<attempt>`, for example `th-12-g3-attach-a1`.
///
/// The provider treats the same token with the same arguments as the same operation, so a
/// retried attempt (or a restarted control plane) never claims a second machine. It is at most
/// 64 characters and matches `[a-z0-9][a-z0-9-]*`, which is AG2's rule for `ClientToken`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ClientToken(String);

impl ClientToken {
    /// Builds the token of one transition.
    ///
    /// # Errors
    /// [`ClientTokenError::BadSandbox`] for a sandbox id outside the alphabet and
    /// [`ClientTokenError::TooLong`] when the token would exceed 64 characters.
    pub fn for_transition(
        sandbox: &str,
        generation: u64,
        transition: Transition,
        attempt: u64,
    ) -> Result<Self, ClientTokenError> {
        let mut chars = sandbox.chars();
        let first_ok = chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
        if !first_ok
            || !sandbox
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            return Err(ClientTokenError::BadSandbox);
        }
        let token = format!(
            "{sandbox}-g{generation}-{}-a{attempt}",
            transition.as_str().replace('_', "-")
        );
        if token.len() > MAX_LEN {
            return Err(ClientTokenError::TooLong);
        }
        Ok(Self(token))
    }

    /// The token text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClientToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
