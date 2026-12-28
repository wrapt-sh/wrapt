//! The creation sources of the first-party plugins (ADR-0126 section 6): what each of them has
//! from before its switch, for an administrator's back-fill.

use std::sync::Arc;

use wrapt_directory::BackfillSources;

use crate::Platform;

/// The sources whose earlier records can be added.
pub(crate) fn wired(_: &Platform) -> Arc<BackfillSources> {
    Arc::default()
}
