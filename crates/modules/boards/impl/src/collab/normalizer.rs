//! The document normalizer (ADR-0101 section 2) as the runtime's `DocumentHook`.

use wrapt_collab::DocumentHook;
use yrs::Doc;

use super::model;

/// Repairs dangling connector ends and orphaned children after load and after every update.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoardNormalizer;

impl DocumentHook for BoardNormalizer {
    fn on_load(&self, doc: &mut Doc) {
        model::normalize(doc);
    }

    fn after_update(&self, doc: &mut Doc, _origin: Option<i64>) {
        model::normalize(doc);
    }

    fn validates_updates(&self) -> bool {
        true
    }

    /// The item, frame and text limits of ADR-0101 section 2 hold for live frames too, not only
    /// for server operations.
    fn validate_update(&self, live: &Doc, candidate: &Doc) -> Result<(), String> {
        model::check_candidate(live, candidate)
    }
}
