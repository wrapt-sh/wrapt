//! Route bookkeeping shared by the layers (plan D5, D11).
//!
//! [`ApiRouter`](crate::ApiRouter) fills the [`RouteTable`] with the item custom methods it
//! registers at internal paths; the pre-routing rewrite reads it to find them, and the
//! request-context layer maps a matched internal template back to the public one so logs, spans
//! and rate limits see `/api/v1/widgets/{key}:archive`.

use std::fmt;
use std::sync::Arc;

/// The operation label of a request that matched no route. The raw path of such a request can
/// carry an email or a secret, so telemetry sees this constant instead.
pub const UNMATCHED_OPERATION: &str = "<unmatched>";

/// The public route template of a request, e.g. `/api/v1/widgets/{key}`; [`UNMATCHED_OPERATION`] when
/// no route matched.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OperationPath(pub String);

impl fmt::Display for OperationPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An item custom method registered at an internal path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionRoute {
    /// The public template, e.g. `/api/v1/widgets/{key}:archive`.
    pub public: String,
    /// The template axum routes, e.g. `/api/v1/widgets/{key}/__wrapt_action__/archive`.
    pub internal: String,
    /// The action name, e.g. `archive`.
    pub action: String,
}

/// The dispatcher's templates and their actions.
///
/// A clone shares the entries: axum clones a middleware's state into every route, and the
/// composed application has over a thousand of them.
#[derive(Debug, Clone, Default)]
pub struct RouteTable {
    actions: Arc<Vec<ActionRoute>>,
}

impl RouteTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records an action route.
    pub fn add(&mut self, action: ActionRoute) {
        Arc::make_mut(&mut self.actions).push(action);
    }

    /// Adds every entry of `other`.
    pub fn merge(&mut self, other: Self) {
        Arc::make_mut(&mut self.actions).extend(Arc::unwrap_or_clone(other.actions));
    }

    /// The registered action routes.
    #[must_use]
    pub fn actions(&self) -> &[ActionRoute] {
        &self.actions
    }

    /// The table for routes nested under `prefix` (the same join axum's `nest` applies).
    #[must_use]
    pub fn prefixed(&self, prefix: &str) -> Self {
        Self {
            actions: Arc::new(
                self.actions
                    .iter()
                    .map(|a| ActionRoute {
                        public: join_nested(prefix, &a.public),
                        internal: join_nested(prefix, &a.internal),
                        action: a.action.clone(),
                    })
                    .collect(),
            ),
        }
    }

    /// The public template for an internal template, if `matched` is an action route.
    #[must_use]
    pub fn public_template(&self, matched: &str) -> Option<&str> {
        self.actions
            .iter()
            .find(|a| a.internal == matched)
            .map(|a| a.public.as_str())
    }
}

/// Joins a nesting prefix and a route path the way axum's `nest` does.
pub(crate) fn join_nested(prefix: &str, path: &str) -> String {
    let path = if path.is_empty() { "/" } else { path };
    if prefix.ends_with('/') {
        format!("{prefix}{}", path.trim_start_matches('/'))
    } else if path == "/" {
        prefix.to_owned()
    } else {
        format!("{prefix}{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_action_maps_back_to_its_public_template() {
        let mut table = RouteTable::new();
        assert!(table.public_template("/w/{key}").is_none());
        table.add(ActionRoute {
            public: "/w/{key}:stop".into(),
            internal: "/w/{key}/__wrapt_action__/stop".into(),
            action: "stop".into(),
        });
        let mut other = RouteTable::default();
        other.add(ActionRoute {
            public: "/v/{key}:go".into(),
            internal: "/v/{key}/__wrapt_action__/go".into(),
            action: "go".into(),
        });
        table.merge(other);
        assert_eq!(table.actions().len(), 2);
        assert_eq!(
            table.public_template("/w/{key}/__wrapt_action__/stop"),
            Some("/w/{key}:stop")
        );
        assert_eq!(table.public_template("/w/{key}"), None);
    }

    #[test]
    fn a_clone_shares_the_entries_until_one_side_changes() {
        let mut table = RouteTable::new();
        table.add(ActionRoute {
            public: "/w/{key}:stop".into(),
            internal: "/w/{key}/__wrapt_action__/stop".into(),
            action: "stop".into(),
        });
        // A middleware's state is cloned into every route: copying the table there made each start
        // cost routes times actions.
        let mut copy = table.clone();
        assert!(Arc::ptr_eq(&table.actions, &copy.actions));
        copy.merge(table.prefixed("/api"));
        assert_eq!((table.actions().len(), copy.actions().len()), (1, 2));
    }

    #[test]
    fn nesting_prefixes_both_templates() {
        let mut table = RouteTable::new();
        table.add(ActionRoute {
            public: "/w/{key}:stop".into(),
            internal: "/w/{key}/__wrapt_action__/stop".into(),
            action: "stop".into(),
        });
        for prefix in ["/api/v1", "/api/v1/"] {
            let nested = table.prefixed(prefix);
            assert_eq!(nested.actions()[0].public, "/api/v1/w/{key}:stop");
            assert_eq!(
                nested.actions()[0].internal,
                "/api/v1/w/{key}/__wrapt_action__/stop"
            );
        }
    }
}
