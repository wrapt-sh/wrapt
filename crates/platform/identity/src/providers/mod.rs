//! The sign-in provider registry (OS6b, ADR-0120 sections 3 and 4): which ways of signing in an
//! instance offers, the sealed client secret of a database-sourced OIDC provider, and the effective
//! list the sign-in path reads (database rows merged with the configuration defaults).

pub(crate) mod model;
pub(crate) mod secret;
mod service;
mod test;

pub use model::{
    AuthProvider, CredentialSource, NewAuthProvider, Preset, ProviderCredentials, ProviderKind,
    UpdateAuthProvider,
};
pub use test::{
    CheckCode, CheckId, CheckStatus, ProviderTestCheck, ProviderTestResult, ProviderTestTarget,
};
