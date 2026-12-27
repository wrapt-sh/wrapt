//! The exact tool list of an agent grant (AG6d D7, ADR-0012).

use crate::spec::Access;
use crate::toolset::Toolset;

/// Whether a frozen tool list admits a tool. `toolset:<id>` admits the **read** tools of that
/// toolset; `tool:<name>` admits exactly that tool (by doc name, `tasks.create`). Anything else
/// admits nothing. A write tool added later to an allowed toolset is neither listed nor callable.
#[must_use]
pub fn tool_admitted(allowed: &[String], name: &str, toolset: Toolset, access: Access) -> bool {
    allowed.iter().any(|entry| {
        if let Some(id) = entry.strip_prefix("toolset:") {
            access == Access::Read && toolset.id() == id
        } else if let Some(wanted) = entry.strip_prefix("tool:") {
            name == wanted
        } else {
            false
        }
    })
}
