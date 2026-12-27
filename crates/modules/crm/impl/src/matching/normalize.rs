//! Email, domain and website normalisation (CC4 D3, ADR-0082).
//!
//! The implementation moved to `wrapt-identifiers` (DR2a); this module keeps the path the CRM
//! and its tests use.

pub use wrapt_identifiers::{
    NormalizeError, NormalizedEmail, NormalizedWebsite, derive_name, normalize_domain,
    normalize_email, normalize_host, normalize_website,
};
