//! `impl Authenticator for Identity`: the adapter between the HTTP layer's authentication
//! extension point (`wrapt_core::auth`, ADR-0004) and [`Identity::resolve`] (plan D15).
//!
//! | `Identity::resolve` result | `Authenticator` result |
//! |---|---|
//! | `Ok(Authentication::Anonymous)` | `Err(Unauthenticated)` |
//! | `Err(IdentityError::Unauthenticated)` | `Err(Unauthenticated)` |
//! | `Err(IdentityError::Db(_))` or `Err(ServiceUnavailable(_))` | `Err(Unavailable)` |
//! | any other error | `Err(Unauthenticated)` |
//! | `Ok(a)` with a principal | `Ok(Authenticated { principal, credential_id, access_fingerprint, csrf_token })` |
//!
//! Resolution only reads credentials, so no other error can arise from a request; if one ever
//! does, the caller is not authenticated rather than let through.

use std::sync::Arc;

use wrapt_core::auth::{AuthError, AuthFuture, Authenticated, Authenticator, Credentials};

use crate::{Authentication, Identity, IdentityError};

impl Authenticator for Identity {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async move {
            let authentication = self.resolve(credentials).await.map_err(|e| match e {
                IdentityError::Db(_) | IdentityError::ServiceUnavailable(_) => {
                    AuthError::Unavailable
                }
                _ => AuthError::Unauthenticated,
            })?;
            adapt(&authentication).ok_or(AuthError::Unauthenticated)
        })
    }
}

/// `None` for anonymous. Each accessor is `Some` exactly when the authentication is not
/// anonymous.
fn adapt(a: &Authentication) -> Option<Authenticated> {
    let principal = match a {
        Authentication::Anonymous => return None,
        Authentication::Session { principal, .. }
        | Authentication::Pat { principal, .. }
        | Authentication::ServiceAccount { principal, .. }
        | Authentication::Agent { principal, .. } => Arc::clone(principal),
    };
    Some(Authenticated {
        principal,
        credential_id: a.credential_id()?,
        access_fingerprint: a.access_fingerprint()?,
        csrf_token: a.csrf_token().map(str::to_owned),
    })
}
