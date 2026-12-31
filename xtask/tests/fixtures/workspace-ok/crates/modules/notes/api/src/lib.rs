//! Contract crate of the notes module.
#![warn(missing_docs)]

/// Service other modules call to reach notes.
#[wrapt_core::contract]
pub trait NotesService {
    /// Number of notes items.
    fn count(&self) -> usize;
}
