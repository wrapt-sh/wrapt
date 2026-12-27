//! The owner's access against what a version declares (LOOP-FR-05): the effective permission of
//! a run is the owner's intersected with the declaration, so a run stops when the owner has lost
//! something it declares.

use std::collections::BTreeSet;

use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, Visibility, decide};
use wrapt_core::principal::{Principal, Role};
use wrapt_loops_api::LoopDefinition;

/// The modules a definition writes through its declared write tools, with the module a tool
/// writes through on the caller's behalf (`campaigns.add_task` makes its task in Tasks as the
/// run, so the run needs Tasks' write scope and policy too).
pub(crate) fn written_modules(def: &LoopDefinition) -> BTreeSet<String> {
    crate::definition::written_modules(&def.writes)
}

/// What `principal` lacks of the declaration, as a content-free sentence ("The owner lost access
/// to notes, tasks."), or `None` when it holds everything declared. A run reads whatever its
/// owner can read (D9), so only the written modules and the owner's standing are checked.
pub(crate) fn gap(principal: &Principal, def: &LoopDefinition) -> Option<String> {
    let mut lost: BTreeSet<String> = BTreeSet::new();
    let writes = written_modules(def);
    fn org(module: &str) -> Resource<'_> {
        Resource {
            id: Uuid::nil(),
            module,
            visibility: Visibility::Org,
            acl_principals: &[],
            data_class: None,
        }
    }
    for m in &writes {
        if decide(principal, Action::Write, &org(m)) != Decision::Allow {
            lost.insert(m.clone());
        }
    }
    if lost.is_empty() {
        // A guest holds nothing of the organisation, whatever the loop declares.
        return (principal.role == Role::Guest)
            .then(|| "The owner is no longer a member of the organisation.".to_owned());
    }
    Some(format!(
        "The owner lost access to {}.",
        lost.into_iter().collect::<Vec<_>>().join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{DataClass, DataClassSet, PrincipalKind, ScopeSet};
    use wrapt_loops_api::ReadsDecl;

    use super::*;

    fn owner(role: Role, classes: &[DataClass]) -> Principal {
        let mut set = DataClassSet::new();
        for c in classes {
            set.insert(*c);
        }
        Principal::new(UserId::new(), role, PrincipalKind::Session).with_data_classes(set)
    }

    fn declaring(writes: &[&str]) -> LoopDefinition {
        LoopDefinition {
            reads: ReadsDecl::default(),
            writes: writes.iter().map(|w| (*w).to_owned()).collect(),
            ..LoopDefinition::default()
        }
    }

    #[test]
    fn a_member_holding_the_written_modules_has_no_gap() {
        let def = declaring(&["notes.create"]);
        assert_eq!(gap(&owner(Role::Member, &[]), &def), None);
    }

    #[test]
    fn a_missing_class_is_no_gap_because_a_run_holds_what_its_owner_holds() {
        let def = declaring(&[]);
        assert_eq!(gap(&owner(Role::Member, &[]), &def), None);
    }

    #[test]
    fn a_guest_has_lost_every_written_module_and_the_organisation() {
        let def = declaring(&["notes.create"]);
        assert_eq!(
            gap(&owner(Role::Guest, &[]), &def).as_deref(),
            Some("The owner lost access to notes.")
        );
        assert!(gap(&owner(Role::Guest, &[]), &declaring(&[])).is_some());
    }

    #[test]
    fn the_partner_tools_need_the_crm_tasks_and_notes_the_owner_may_write() {
        let narrowed = owner(Role::Member, &[]).with_scopes(ScopeSet::default());
        assert_eq!(
            gap(&narrowed, &declaring(&["campaigns.upsert_partner"])).as_deref(),
            Some("The owner lost access to campaigns, crm.")
        );
        assert_eq!(
            gap(&narrowed, &declaring(&["campaigns.log_feedback"])).as_deref(),
            Some("The owner lost access to campaigns, notes, tasks.")
        );
    }

    #[test]
    fn a_narrowed_agent_principal_is_a_gap_on_a_written_module() {
        let def = declaring(&["tasks.create"]);
        let narrowed = owner(Role::Member, &[]).with_scopes(ScopeSet::default());
        assert_eq!(
            gap(&narrowed, &def).as_deref(),
            Some("The owner lost access to tasks.")
        );
    }

    #[test]
    fn a_plugin_write_is_a_write_on_the_plugins_module() {
        let def = declaring(&["acme-sync.push"]);
        assert_eq!(
            written_modules(&def),
            BTreeSet::from(["plugins".to_owned()])
        );
        assert_eq!(gap(&owner(Role::Member, &[]), &def), None);
        let narrowed = owner(Role::Member, &[]).with_scopes(ScopeSet::default());
        assert_eq!(
            gap(&narrowed, &def).as_deref(),
            Some("The owner lost access to plugins.")
        );
    }
}
