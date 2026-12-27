//! Contract crate of the notes module.
#![warn(missing_docs)]

/// Service other modules call to reach notes.
pub trait NotesService {
    /// Number of notes items.
    fn count(&self) -> usize;
}
