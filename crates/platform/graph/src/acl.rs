//! Access-control inputs of the graph (ADR-0009): the ACL columns and on whose behalf a link is
//! written. The viewer is the request's [`Principal`]; the rule itself lives in `wrapt-authz`.

use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::principal::{DataClass, Principal};

/// The access-control columns of an entity, copied from its module row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Acl {
    /// Who can see the entity exist.
    pub visibility: Visibility,
    /// Principals (users and groups) that can see it regardless of `visibility`.
    pub principals: Vec<Uuid>,
    /// The data class gating its content (ADR-0009), if any.
    pub data_class: Option<DataClass>,
}

impl Acl {
    /// Visible to the whole organisation, no data class.
    #[must_use]
    pub fn org() -> Self {
        Self {
            visibility: Visibility::Org,
            principals: Vec::new(),
            data_class: None,
        }
    }
}

/// On whose behalf a link is written.
#[derive(Debug, Clone, Copy)]
pub enum Access<'a> {
    /// A person (or an agent acting for one): both endpoints must be readable by the viewer.
    Viewer(&'a Principal),
    /// A link the system derives; no read check.
    System,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_acl_is_open_and_ungated() {
        let acl = Acl::org();
        assert_eq!(acl.visibility, Visibility::Org);
        assert!(acl.principals.is_empty() && acl.data_class.is_none());
    }
}
