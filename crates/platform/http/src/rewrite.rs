//! The pre-routing action rewrite (plan D11).
//!
//! axum 0.8 pins matchit 0.8, which cannot register `/{key}:stop`. `ApiRouter` registers such an
//! item custom method at the internal path `/{key}/__wrapt_action__/stop`; this module maps the
//! public request path to it before routing, so axum captures every parameter exactly once.

use crate::router::{ActionRoute, RouteTable};

/// The reserved path segment of internal action routes.
pub(crate) const ACTION_SEGMENT: &str = "__wrapt_action__";

/// What to do with a request path before routing.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Rewrite {
    /// Route the path as it is.
    Unchanged,
    /// Route this internal path instead.
    To(String),
    /// The path names the internal segment directly: it is not a public address, so the layered
    /// 404 fallback answers.
    Hidden,
}

impl RouteTable {
    /// Maps a public request path to the internal path of the action it names, if any.
    pub(crate) fn rewrite(&self, path: &str) -> Rewrite {
        if path.split('/').any(|segment| segment == ACTION_SEGMENT) {
            return Rewrite::Hidden;
        }
        let Some((head, last)) = path.rsplit_once('/') else {
            return Rewrite::Unchanged;
        };
        let Some((key, action)) = last.rsplit_once(':') else {
            return Rewrite::Unchanged;
        };
        if key.is_empty() {
            return Rewrite::Unchanged;
        }
        let matched = self
            .actions()
            .iter()
            .any(|route| route.action == action && head_matches(route, head));
        if matched {
            Rewrite::To(format!("{head}/{key}/{ACTION_SEGMENT}/{action}"))
        } else {
            Rewrite::Unchanged
        }
    }
}

/// Whether `head` (the request path without its last segment) fits the public template of
/// `route` without its last segment: static segments equal, `{param}` one non-empty segment.
fn head_matches(route: &ActionRoute, head: &str) -> bool {
    let Some((template_head, _)) = route.public.rsplit_once('/') else {
        return false;
    };
    let mut template = template_head.split('/');
    let mut request = head.split('/');
    loop {
        match (template.next(), request.next()) {
            (None, None) => return true,
            (Some(t), Some(r)) => {
                let is_param = t.starts_with('{') && t.ends_with('}');
                if is_param {
                    if r.is_empty() {
                        return false;
                    }
                } else if t != r {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn table() -> RouteTable {
        let mut table = RouteTable::new();
        for (public, internal, action) in [
            ("/w/{key}:stop", "/w/{key}/__wrapt_action__/stop", "stop"),
            (
                "/t/{thing}/parts/{part}:stop",
                "/t/{thing}/parts/{part}/__wrapt_action__/stop",
                "stop",
            ),
            ("/w/{key}:go", "/w/{key}/__wrapt_action__/go", "go"),
        ] {
            table.add(ActionRoute {
                public: public.into(),
                internal: internal.into(),
                action: action.into(),
            });
        }
        table
    }

    #[rstest]
    #[case("/w/T-1:stop", Rewrite::To("/w/T-1/__wrapt_action__/stop".into()))]
    #[case("/w/T-1:go", Rewrite::To("/w/T-1/__wrapt_action__/go".into()))]
    #[case(
        "/w/stripe:acme:cus_1:stop",
        Rewrite::To("/w/stripe:acme:cus_1/__wrapt_action__/stop".into())
    )]
    #[case(
        "/t/a/parts/b:stop",
        Rewrite::To("/t/a/parts/b/__wrapt_action__/stop".into())
    )]
    #[case("/w/T-1:nope", Rewrite::Unchanged)]
    #[case("/w/stripe:acme:cus_1", Rewrite::Unchanged)]
    #[case("/w/:stop", Rewrite::Unchanged)]
    #[case("/x/T-1:stop", Rewrite::Unchanged)]
    #[case("/t/parts/b:stop", Rewrite::Unchanged)]
    #[case("/t//parts/b:stop", Rewrite::Unchanged)]
    #[case("/w/T-1/extra:stop", Rewrite::Unchanged)]
    #[case("/w:query", Rewrite::Unchanged)]
    #[case("/w/T-1", Rewrite::Unchanged)]
    #[case("/", Rewrite::Unchanged)]
    #[case("w:stop", Rewrite::Unchanged)]
    #[case("/w/T-1/__wrapt_action__/stop", Rewrite::Hidden)]
    #[case("/__wrapt_action__", Rewrite::Hidden)]
    #[case(
        "/w/__wrapt_action__:stop",
        Rewrite::To("/w/__wrapt_action__/__wrapt_action__/stop".into())
    )]
    fn rewriting(#[case] path: &str, #[case] expected: Rewrite) {
        assert_eq!(table().rewrite(path), expected);
    }
}
