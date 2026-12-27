//! The sandbox egress contract (ADR-0055 as built, AG3): host names and patterns, the checked-in
//! global lists, the pure effective-policy function, the address guard, the internal-API DTOs and
//! the `EgressDirectory` trait.
#![warn(missing_docs)]

pub mod directory;
pub mod guard;
pub mod host;
pub mod internal;
pub mod lists;
pub mod policy;

pub use directory::{DirectoryError, EgressDirectory};
pub use guard::{AddressGuard, is_forbidden};
pub use host::{Host, HostError, HostPattern};
pub use lists::GlobalLists;
pub use policy::{
    Basis, Decision, DenyReason, EffectivePolicy, ExceptionAuthority, PolicyInputs, Scheme,
};

/// The service name.
pub const SERVICE: &str = "egress";
