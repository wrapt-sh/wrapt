//! Authorization of every Revenue service method (plan D2, PRD-09 section 11, ADR-0009).
//!
//! Every response with a revenue number needs `dc:revenue`; a missing class is `403
//! data_class_required`, not a hidden resource. Customer emails and addresses additionally need
//! `dc:crm.pii`. Guests are refused. Revenue admins are org admins holding `dc:revenue`.

use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, decide, effective_classes, is_system};
use wrapt_core::principal::{DataClass, Principal, Role};
use wrapt_revenue_api::{MODULE, RevenueError};

/// What a service method needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// `revenue:read` and `dc:revenue`: every number.
    Read,
    /// `revenue:write` and `dc:revenue`: segments, mapping, overrides, exclusions, seat settings.
    Write,
    /// `revenue:admin`, `dc:revenue` and an org admin: sources, builds, methodology.
    Admin,
    /// `revenue:read` only: the price catalog holds list prices, not revenue figures, so it needs
    /// no data class (2026-11-12).
    Catalog,
}

impl Need {
    const fn action(self) -> Action {
        match self {
            Self::Read | Self::Catalog => Action::Read,
            Self::Write => Action::Write,
            Self::Admin => Action::Admin,
        }
    }
}

/// The resource every Revenue check judges: the module as one org-visible, `revenue`-classed
/// thing (Revenue has no graph entities).
const fn resource(class: Option<DataClass>) -> Resource<'static> {
    Resource {
        id: Uuid::nil(),
        module: MODULE,
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: class,
    }
}

/// Checks `need` for `principal`.
///
/// # Errors
/// `NotFound` for a guest or a token without the module scope (the module does not exist for
/// them), `Forbidden` for a missing write or admin right, `DataClassRequired` without
/// `dc:revenue`.
pub fn authorize(principal: &Principal, need: Need) -> Result<(), RevenueError> {
    if is_system(principal) {
        return Ok(());
    }
    if principal.role == Role::Guest {
        return Err(RevenueError::NotFound);
    }
    // Scope and role first, without the class: the class answer is its own 403.
    match decide(principal, need.action(), &resource(None)) {
        Decision::Allow => {}
        Decision::NotFound => return Err(RevenueError::NotFound),
        Decision::Forbidden(_) => return Err(RevenueError::Forbidden),
    }
    if need == Need::Catalog || effective_classes(principal).contains(DataClass::Revenue) {
        Ok(())
    } else {
        Err(RevenueError::DataClassRequired)
    }
}

/// Whether `principal` may see customer emails and addresses: `dc:revenue` and `dc:crm.pii`.
#[must_use]
pub fn can_see_customer_pii(principal: &Principal) -> bool {
    if is_system(principal) {
        return true;
    }
    let held = effective_classes(principal);
    held.contains(DataClass::Revenue) && held.contains(DataClass::CrmPii)
}
