//! Wire contracts of the chat stream. [`v1`] is the normalized event schema of ADR-0052
//! section 7; later versions get their own module and the envelope's `v` field says which one a
//! chunk uses.

pub mod v1;
