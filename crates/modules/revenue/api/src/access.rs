//! Scope names of the module (guide section 0).

/// Reads (`revenue:read`).
pub const SCOPE_READ: &str = "revenue:read";
/// Segments and the Unmapped queue (`revenue:write`); overrides, exclusions, seat settings and
/// manual mapping writes also need the revenue admin capability (`revenue:admin`).
pub const SCOPE_WRITE: &str = "revenue:write";
/// Sources, builds and methodology (`revenue:admin`).
pub const SCOPE_ADMIN: &str = "revenue:admin";
