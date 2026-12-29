//! Authorization (ADR-0009): who may see and do what.
//!
//! Pure functions over [`Principal`] and [`Resource`]; no IO, no database types (ADR-0002: this
//! crate is platform layer 0 and never reaches sqlx, axum, reqwest or tokio).
//!
//! * [`decide`] and [`require`] answer "may this principal do this action to this resource";
//! * [`can_see`] answers existence and content visibility;
//! * [`visibility_predicate`] is the same rule as a SQL fragment of parts, pushed onto a query by
//!   `wrapt_db::fragment::push`, so the Rust and SQL rules cannot drift (they share
//!   [`effective_classes`] and [`module_readable`] and are tested against each other);
//! * [`visibility_predicate_multi`] is its Content-level form (`data_classes <@`) for rows with
//!   several data classes;
//! * [`visibility_predicate_classes`] is the Content-level form for rows that carry both
//!   `data_class` and `data_classes` (`graph.entity`, `events.activity`); [`snapshot_predicate`]
//!   judges a stored snapshot row and [`holds_classes`] is its Rust counterpart for a set.

mod decision;
mod error;
mod policy;
mod predicate;

pub use decision::{
    Action, Decision, ModuleAction, ParseActionError, ProjectDecision, ProjectFacts, Reason,
    Resource, Visibility, Visible, can_see, contact_administrable, contact_opens_in_crm,
    contact_visible, decide, decide_in_project, effective_classes, is_system, module_readable,
    module_writable, project_visible,
};
pub use error::{AuthzError, check_batch, require, require_admin, require_step_up};
pub use policy::{WriteDecision, agent_write_policy};
pub use predicate::{
    ModuleTerm, ProjectTerm, SqlFragment, SqlPart, SqlValue, holds_classes, project_predicate,
    snapshot_predicate, snapshot_predicate_in_project, visibility_predicate,
    visibility_predicate_classes, visibility_predicate_classes_in_project,
    visibility_predicate_in_project, visibility_predicate_multi,
    visibility_predicate_multi_in_project,
};
pub use wrapt_core::principal::{
    AgentScope, Confidence, DataClass, DataClassSet, LimitedEntity, MODULES, ModuleName, PolicyKey,
    PolicyMode, Principal, PrincipalKind, PrincipalParseError, ResourceLimit, Role, SYSTEM_USER_ID,
    Scope, ScopeLevel, ScopeSet, WritePolicies,
};
pub use wrapt_core::principal::{ModuleOff, ProjectScope, ProjectSet, ProjectSlug};
