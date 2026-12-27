//! [`Delegation`]: the right of one plugin to run a foundation's statements inside its own
//! transaction (ADR-0126, section 2).

use crate::Schema;

/// A permit for `Tx::delegated`: the dependent plugin's id, the schemas of that plugin whose
/// transactions may open the scope (`callers`), and the foundation's schema the scope runs as.
///
/// A `Delegation` is not a capability a module can make for itself. Only the composition root
/// builds one, from the plugin catalog, for a (dependent, foundation) pair the manifests allow
/// (`foundation-delegation`); `cargo xtask arch-check` allows [`issue`](Delegation::issue) only in
/// `crates/apps/app/src/` and in `wrapt-db`. The database enforces the same pair independently:
/// the dependent's login role is a member of the foundation's schema role only when the
/// foundation's `migrators.toml` entry lists it in `delegates`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    dependent: String,
    callers: Vec<Schema>,
    foundation: Schema,
}

impl Delegation {
    /// Issues the delegation of `foundation` to plugin `dependent`, usable from transactions of
    /// the `callers` schemas.
    ///
    /// Only the composition root calls this, from the plugin catalog, for a pair the manifests
    /// allow; `cargo xtask arch-check` enforces it.
    #[doc(hidden)]
    #[must_use]
    pub fn issue(
        dependent: &str,
        callers: impl IntoIterator<Item = Schema>,
        foundation: Schema,
    ) -> Self {
        Self {
            dependent: dependent.to_owned(),
            callers: callers.into_iter().collect(),
            foundation,
        }
    }

    /// The dependent plugin's id.
    #[must_use]
    pub fn dependent(&self) -> &str {
        &self.dependent
    }

    /// The schemas whose transactions may open the scope.
    #[must_use]
    pub fn callers(&self) -> &[Schema] {
        &self.callers
    }

    /// The foundation's schema: the scope runs as its role.
    #[must_use]
    pub fn foundation(&self) -> &Schema {
        &self.foundation
    }
}
