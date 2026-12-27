//! Pure identity functions (DR2a): email and domain normalisation, the email HMAC and the company
//! name key. No schema, no I/O.
//!
//! The functions were moved from the CRM (`matching/normalize.rs`) and Analytics (`identity.rs`)
//! without changing an output; the CRM's `normalize_email` and Analytics' `canonical_email`
//! differ on some inputs and both are kept under their own names. `tests/golden/*.json` pins the
//! outputs. [`company_name_key`] is new and has no caller yet.

pub mod domain;
pub mod email;
pub mod hmac;
pub mod name_key;

pub use domain::{
    NormalizeError, NormalizedWebsite, derive_name, normalize_domain, normalize_host,
    normalize_website, registrable_domain,
};
pub use email::{NormalizedEmail, canonical_email, match_key, normalize_email};
pub use hmac::email_hmac;
pub use name_key::company_name_key;
