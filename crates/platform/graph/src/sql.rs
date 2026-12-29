//! SQL fragments other crates push onto their own queries (plan D7).
//!
//! Values are always bound; identifiers are validated.

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, snapshot_predicate_in_project,
    visibility_predicate_classes_in_project,
};
use wrapt_core::principal::{Principal, ProjectSet};
use wrapt_db::fragment;

use crate::{GraphError, GraphRegistry, LinkDirection};

/// `^[a-z_][a-z0-9_]*$`
fn is_alias(s: &str) -> bool {
    let b = s.as_bytes();
    b.first()
        .is_some_and(|c| c.is_ascii_lowercase() || *c == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The modules whose `graph.entity` rows may have no project (ADR-0112 "Authorization": the
/// workspace-level entity types, such as people's own records). A row of any other module with no
/// project is hidden from everyone but the system principal once project isolation is on.
///
/// Decision (PJ5): `threads`, `loops` and `boards` are per-project modules (every thread, loop,
/// run and board belongs to one project, and each module's backfill gives the rows that exist the
/// first project), so none of them is listed here; their graph rows with no project stay hidden
/// until the backfill has run, and the rollout gate waits for it.
pub const WORKSPACE_LEVEL_MODULES: &[&str] = &["identity"];

/// The modules whose `graph.entity` rows may be shared with other projects (ADR-0112, PJ4S): only
/// their rows get the shared arm on `shared_project_ids`; every other module's rows are judged by
/// the home project alone, with the same SQL as before.
pub const SHAREABLE_MODULES: &[&str] = &["meetings"];

/// Facet-name prefixes of search documents that carry the home project's CRM data (PJ4S
/// follow-up, decision 3): the meetings `company_<key>` facet. A reader who reaches a shareable
/// document only through a share must not filter by them, so the search service drops such
/// documents for them before ranking, counting and cursors.
pub const HOME_ONLY_FACET_PREFIXES: &[&str] = &["company_"];

/// The project term of every visibility predicate over `graph.entity` (ADR-0112, plan decision
/// 14): a mixed table whose project column is `project_id`.
const ENTITY_PROJECT: ProjectTerm<'static> =
    ProjectTerm::mixed("project_id", WORKSPACE_LEVEL_MODULES)
        .shared("shared_project_ids", SHAREABLE_MODULES);

/// The module term of every visibility predicate over `graph.entity`: the row's module, and for a
/// contact its openers (ADR-0126 section 9).
const ENTITY_MODULE: ModuleTerm<'static> = ModuleTerm::Sourced {
    module: "module",
    openers: "openers",
};

/// Pushes `wrapt_authz`'s class-set visibility predicate
/// (`visibility_predicate_classes_in_project`) of `principal` over the `graph.entity` row
/// aliased `alias` (ADR-0009, ADR-0112): the one rule SQL and Rust share, so they cannot
/// disagree. With project isolation off (`ProjectSet::Unscoped`) the project and module-off terms
/// emit nothing, so the SQL is the legacy SQL. The
/// fragment is parenthesised and can be a `WHERE` term or a select-list expression.
///
/// # Errors
/// [`GraphError::Invalid`] when `alias` is not `[a-z_][a-z0-9_]*`.
pub(crate) fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
    alias: &str,
    level: Visible,
) -> Result<(), GraphError> {
    let fragment = visibility_predicate_classes_in_project(
        principal,
        alias,
        level,
        ENTITY_MODULE,
        ENTITY_PROJECT,
    )
    .map_err(|_| GraphError::Invalid(format!("`{alias}` is not a valid table alias")))?;
    fragment::push(qb, &fragment);
    Ok(())
}

/// The aliases [`push_activity_visible`] and [`push_activity_in_project`] use inside their
/// subqueries; no outer alias may use them. `graph_activity_shared` is the subject entity of the
/// shared arm (PJ4S) and of the module-off check of both.
const ACTIVITY_NAMED_ALIAS: &str = "graph_activity_named";
const ACTIVITY_ENTITY_ALIAS: &str = "graph_activity_entity";
const ACTIVITY_SHARED_ALIAS: &str = "graph_activity_shared";

fn is_reserved_activity_alias(alias: &str) -> bool {
    [
        ACTIVITY_NAMED_ALIAS,
        ACTIVITY_ENTITY_ALIAS,
        ACTIVITY_SHARED_ALIAS,
    ]
    .contains(&alias)
}

/// The shareable modules' names, as the bound `text[]` the shared arms compare with.
fn shareable_modules() -> Vec<String> {
    SHAREABLE_MODULES.iter().map(|m| (*m).to_owned()).collect()
}

/// The shareable modules the viewer has switched off in `project`.
fn shareable_off_in(viewer: &Principal, project: Uuid) -> Vec<String> {
    viewer
        .modules_off
        .iter()
        .filter(|o| o.project == project && SHAREABLE_MODULES.contains(&o.module.as_str()))
        .map(|o| o.module.clone())
        .collect()
}

/// The project clause of [`push_activity_visible`] for a project-scoped reader: the entry's own
/// project is one of the reader's, or it has none, or its subject entity is of a shareable module
/// and shared into one of the reader's projects that has the module on (the same rule as
/// `wrapt_authz`'s shared arm on `graph.entity`).
fn push_activity_project_term(
    qb: &mut QueryBuilder<Postgres>,
    viewer: &Principal,
    alias: &str,
    ids: &[Uuid],
) {
    qb.push(format!(" and ({alias}.project_id = any("));
    qb.push_bind(ids.to_vec());
    qb.push(format!("::uuid[]) or {alias}.project_id is null"));
    let on: Vec<Uuid> = ids
        .iter()
        .copied()
        .filter(|p| shareable_off_in(viewer, *p).is_empty())
        .collect();
    if !on.is_empty() {
        qb.push(format!(
            " or exists (select 1 from graph.entity {ACTIVITY_SHARED_ALIAS} where \
             {ACTIVITY_SHARED_ALIAS}.id = {alias}.subject_id and {ACTIVITY_SHARED_ALIAS}.module = any("
        ));
        qb.push_bind(shareable_modules());
        qb.push(format!(
            "::text[]) and {ACTIVITY_SHARED_ALIAS}.shared_project_ids && "
        ));
        qb.push_bind(on);
        qb.push("::uuid[])");
    }
    qb.push(")");
}

/// Pushes "the `events.activity` row aliased `alias` belongs to `project`" (a project filter on
/// top of [`push_activity_visible`]): the row's own project is `project` and its subject is not
/// of a module the viewer has off there, or its subject is an entity of a shareable module shared
/// into `project` while that module is on there. The fragment is parenthesised.
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed or reserved `alias`.
pub fn push_activity_in_project(
    qb: &mut QueryBuilder<Postgres>,
    viewer: &Principal,
    alias: &str,
    project: Uuid,
) -> Result<(), GraphError> {
    if !is_alias(alias) || is_reserved_activity_alias(alias) {
        return Err(GraphError::Invalid(format!(
            "`{alias}` is not a valid table alias"
        )));
    }
    let mut off: Vec<String> = viewer
        .modules_off
        .iter()
        .filter(|o| o.project == project)
        .map(|o| o.module.clone())
        .collect();
    // a sourced module's rows (`directory`) are also off where a module that opens it (`crm`) is,
    // while their openers are not known; which openers are on is a question of the row, which
    // `push_activity_visible` asks
    let mut untold = Vec::new();
    for sourced in wrapt_core::principal::SOURCED_MODULES {
        if off
            .iter()
            .any(|o| wrapt_core::principal::module_switched_off_by(sourced, o))
            && !off.iter().any(|o| o == sourced)
        {
            if viewer.sources_off.is_some() {
                untold.push((*sourced).to_owned());
            } else {
                off.push((*sourced).to_owned());
            }
        }
    }
    qb.push(format!("(({alias}.project_id = "));
    qb.push_bind(project);
    if !off.is_empty() {
        qb.push(format!(
            " and not exists (select 1 from graph.entity {ACTIVITY_SHARED_ALIAS} where \
             {ACTIVITY_SHARED_ALIAS}.id = {alias}.subject_id and ({ACTIVITY_SHARED_ALIAS}.module = any("
        ));
        qb.push_bind(off);
        qb.push("::text[])");
        if !untold.is_empty() {
            qb.push(format!(
                " or ({ACTIVITY_SHARED_ALIAS}.openers is null and {ACTIVITY_SHARED_ALIAS}.module = any("
            ));
            qb.push_bind(untold);
            qb.push("::text[]))");
        }
        qb.push("))");
    }
    qb.push(")");
    if shareable_off_in(viewer, project).len() < SHAREABLE_MODULES.len() {
        let on: Vec<String> = shareable_modules()
            .into_iter()
            .filter(|m| !shareable_off_in(viewer, project).contains(m))
            .collect();
        qb.push(format!(
            " or exists (select 1 from graph.entity {ACTIVITY_SHARED_ALIAS} where \
             {ACTIVITY_SHARED_ALIAS}.id = {alias}.subject_id and {ACTIVITY_SHARED_ALIAS}.module = any("
        ));
        qb.push_bind(on);
        qb.push("::text[]) and ");
        qb.push_bind(project);
        qb.push(format!(
            "::uuid = any({ACTIVITY_SHARED_ALIAS}.shared_project_ids))"
        ));
    }
    qb.push(")");
    Ok(())
}

/// Pushes THE read rule of `events.activity` rows onto the caller's query (ADR-0006 "Activity",
/// ADR-0009 "As built (multi-class-entities)"); every reader of `events.activity` must use it
/// (the activity API, the Home feed, MCP `activity.recent`). The fragment is parenthesised and is
/// the conjunction of:
///
/// 1. `wrapt_authz::snapshot_predicate_in_project`: the stored snapshot's principal term, both
///    class terms (`data_class` and `data_classes`) and, once project isolation is on, the project
///    term over `project_id` (an entry with no project passes it: the entities it names carry the
///    per-project null rule in term 2) and the containment of `acl_projects` (every project of a
///    link entry's conjunction, ADR-0112 plan decision 14b), with no module or resource-limit
///    term;
///    For a project-scoped reader the project term is also true when the subject entity is of a
///    shareable module and shared into one of the reader's projects where that module is on (PJ4S);
/// 2. every entity the row names (`subject_id` and each of `related_ids`, so both endpoints of a
///    link entry and the winner of a merge entry) exists in state `active`, `archived` or
///    `merged` and passes [`push_visible`] at [`Visible::Content`] now, with its own module (the
///    module-scope and resource-limit terms) and its live ACL. An unknown id hides the row.
///
/// `merged` is admitted because a merge entry's subject is the loser, which keeps its last ACL
/// row; deleted, purged and erased entities hide their entries. A revoked member, a lost class or
/// a narrowed token therefore hides old rows without rewriting them. For the system principal
/// term 1 and the visibility of term 2 are `(true)`, but the state filter still applies.
///
/// `alias` is the `events.activity` row's alias (`^[a-z_][a-z0-9_]*$`, not one of the reserved
/// inner aliases `graph_activity_named` and `graph_activity_entity`). It runs as the module role
/// (`SELECT` on `graph.entity`).
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed or reserved `alias`.
pub fn push_activity_visible(
    qb: &mut QueryBuilder<Postgres>,
    viewer: &Principal,
    alias: &str,
) -> Result<(), GraphError> {
    if !is_alias(alias) || is_reserved_activity_alias(alias) {
        return Err(GraphError::Invalid(format!(
            "`{alias}` is not a valid table alias"
        )));
    }
    // A project-scoped reader (not the system principal) also reads the entries of an entity
    // shared into its projects (PJ4S); `All`, `Unscoped` and the system keep the legacy SQL.
    let scoped = match &viewer.projects {
        ProjectSet::List(ids) if !viewer.is_system() => Some(ids),
        _ => None,
    };
    let snapshot = snapshot_predicate_in_project(
        viewer,
        alias,
        if scoped.is_some() {
            ProjectTerm::None
        } else {
            ProjectTerm::own("project_id", ProjectScope::Optional)
        },
    )
    .map_err(|_| GraphError::Invalid(format!("`{alias}` is not a valid table alias")))?;
    qb.push("(");
    fragment::push(qb, &snapshot);
    if let Some(ids) = scoped {
        push_activity_project_term(qb, viewer, alias, ids);
    }
    if let ProjectSet::List(ids) = &viewer.projects {
        // a conjunction entry names several projects and needs membership in all of them
        qb.push(format!(
            " and ({alias}.acl_projects is null or {alias}.acl_projects <@ "
        ));
        qb.push_bind(ids.clone());
        qb.push("::uuid[])");
    }
    qb.push(format!(
        " and not exists (select 1 from unnest(array[{alias}.subject_id] || {alias}.related_ids) \
         as {ACTIVITY_NAMED_ALIAS}(id) where not exists (select 1 from graph.entity \
         {ACTIVITY_ENTITY_ALIAS} where {ACTIVITY_ENTITY_ALIAS}.id = {ACTIVITY_NAMED_ALIAS}.id \
         and {ACTIVITY_ENTITY_ALIAS}.state in ('active', 'archived', 'merged') and "
    ));
    push_visible(qb, viewer, ACTIVITY_ENTITY_ALIAS, Visible::Content)?;
    qb.push(")))");
    Ok(())
}

/// The alias of the probe's `graph.link`; no outer alias may use it.
const PROBE_ALIAS: &str = "graph_link_probe";

/// `^[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*$`, with a table part other than [`PROBE_ALIAS`]
fn is_row_id(s: &str) -> bool {
    s.split_once('.').is_some_and(|(table, column)| {
        is_alias(table) && is_alias(column) && table != PROBE_ALIAS && table != READABLE_ALIAS
    })
}

/// The alias of the entity row inside [`push_readable`]; no outer alias may use it.
const READABLE_ALIAS: &str = "graph_readable_entity";

/// Pushes "the entity `id_column` names is live and `viewer` can read its content" onto the
/// caller's query: an `EXISTS` over `graph.entity` that holds only `active` and `archived` rows
/// and `wrapt_authz`'s visibility predicate at [`Visible::Content`] over the entity's own
/// module (ADR-0009), the one rule SQL and Rust share. The fragment is parenthesised and a
/// `NULL` or unknown id yields false.
///
/// `id_column` is the outer row's id column qualified with the outer alias
/// (`^[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*$`, for example `c.subject_id`); the inner alias is
/// `graph_readable_entity`, which an outer alias may not use. It runs as the module role
/// (`SELECT` on `graph.entity`).
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed or unqualified `id_column`.
pub fn push_readable(
    qb: &mut QueryBuilder<Postgres>,
    viewer: &Principal,
    id_column: &str,
) -> Result<(), GraphError> {
    if !is_row_id(id_column) {
        return Err(GraphError::Invalid(format!(
            "`{id_column}` is not a valid row id column"
        )));
    }
    qb.push(format!(
        "(exists (select 1 from graph.entity {READABLE_ALIAS} where {READABLE_ALIAS}.id = {id_column} \
         and {READABLE_ALIAS}.state in ('active', 'archived') and "
    ));
    push_visible(qb, viewer, READABLE_ALIAS, Visible::Content)?;
    qb.push("))");
    Ok(())
}

/// Pushes ` LEFT JOIN graph.entity <alias> ON <alias>.id = <subject_column>`, the JOIN form of
/// [`push_readable`] (PF-01): a planner can turn it into one hash join where the `EXISTS` becomes
/// a hashed subplan over the whole table. Pair it with [`push_readable_on`] in the `WHERE` (or a
/// `FILTER`) of the same statement; an unmatched or `NULL` subject leaves `<alias>` all `NULL`, so
/// the predicate is not true. The caller handles a `NULL` subject it wants to keep
/// (`subject IS NULL OR <predicate>`), and must not negate the predicate.
///
/// `subject_column` is qualified like `push_readable`'s `id_column`; `alias` is
/// `^[a-z_][a-z0-9_]*$` and not `graph_readable_entity`.
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed `subject_column` or `alias`.
pub fn push_readable_join(
    qb: &mut QueryBuilder<Postgres>,
    subject_column: &str,
    alias: &str,
) -> Result<(), GraphError> {
    if !is_row_id(subject_column) {
        return Err(GraphError::Invalid(format!(
            "`{subject_column}` is not a valid row id column"
        )));
    }
    if !is_alias(alias) || alias == READABLE_ALIAS || alias == PROBE_ALIAS {
        return Err(GraphError::Invalid(format!(
            "`{alias}` is not a valid table alias"
        )));
    }
    qb.push(format!(
        " LEFT JOIN graph.entity {alias} ON {alias}.id = {subject_column}"
    ));
    Ok(())
}

/// Pushes the readability predicate over the entity row aliased `alias` by
/// [`push_readable_join`]: the same terms [`push_readable`] has inside its `EXISTS` (state
/// `active` or `archived`, and the visibility predicate at [`Visible::Content`] over the
/// entity's own module). The fragment is parenthesised.
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed `alias`.
pub fn push_readable_on(
    qb: &mut QueryBuilder<Postgres>,
    viewer: &Principal,
    alias: &str,
) -> Result<(), GraphError> {
    if !is_alias(alias) {
        return Err(GraphError::Invalid(format!(
            "`{alias}` is not a valid table alias"
        )));
    }
    qb.push(format!("({alias}.state in ('active', 'archived') and "));
    push_visible(qb, viewer, alias, Visible::Content)?;
    qb.push(")");
    Ok(())
}

/// Pushes the filter "this row is linked with `target` by `kind`" onto the caller's query
/// (plan D7, "Filter by link"): `row IN (select .. union all select ..)` over `graph.link`,
/// one index-only arm per direction, so the planner can start from the link side (PF-09).
///
/// * `row_id` is the outer row's id column, qualified with the outer table's alias
///   (`^[a-z_][a-z0-9_]*\.[a-z_][a-z0-9_]*$`, for example `t.id`), pushed as text; kind and
///   target are bound. A bare column is refused because inside the probe it would bind to
///   `graph.link`'s own columns; the probe's alias is `graph_link_probe`, which an outer alias
///   may not use.
/// * [`LinkDirection::Out`]: the row links to the target (`from_id = row`); `In`: the target
///   links to the row; `Both`, and any direction for a symmetric kind, match either.
///
/// The fragment does not filter link visibility: the rows are the module's own, and the caller
/// resolved the target for the viewer. It runs as the module role (`SELECT` on `graph.link`).
///
/// # Errors
/// [`GraphError::Invalid`] for a malformed or unqualified `row_id` or a link kind the registry
/// does not know.
pub fn linked_to(
    qb: &mut QueryBuilder<Postgres>,
    registry: &GraphRegistry,
    row_id: &str,
    kind: &str,
    target: Uuid,
    direction: LinkDirection,
) -> Result<(), GraphError> {
    if !is_row_id(row_id) {
        return Err(GraphError::Invalid(format!(
            "`{row_id}` is not a valid row id column"
        )));
    }
    let spec = registry
        .link_kind(kind)
        .ok_or_else(|| GraphError::Invalid(format!("unknown link kind `{kind}`")))?;
    let direction = if spec.symmetric {
        LinkDirection::Both
    } else {
        direction
    };
    // (selected column, filtered column): the row ids come out of the link side
    let arms: &[(&str, &str)] = match direction {
        LinkDirection::Out => &[("from_id", "to_id")],
        LinkDirection::In => &[("to_id", "from_id")],
        LinkDirection::Both => &[("from_id", "to_id"), ("to_id", "from_id")],
    };
    qb.push(format!("({row_id} in ("));
    for (i, (row_side, target_side)) in arms.iter().enumerate() {
        if i > 0 {
            qb.push(" union all ");
        }
        qb.push(format!(
            "select {PROBE_ALIAS}.{row_side} from graph.link {PROBE_ALIAS} where {PROBE_ALIAS}.{target_side} = "
        ));
        qb.push_bind(target);
        qb.push(format!(" and {PROBE_ALIAS}.kind = "));
        qb.push_bind(kind.to_owned());
    }
    qb.push("))");
    Ok(())
}

/// The alias of the entity row inside [`shared_project_ids_of`].
const SHARED_IDS_ALIAS: &str = "graph_shared_entity";

/// A scalar subquery giving the projects the entity `id_column` is shared with
/// (`graph.entity.shared_project_ids`, PJ4S; `NULL` when the entity has no graph row). A module
/// that mirrors its own share table compares its copy with this one (ADR-0002, Calls between
/// modules: platform tables are read through what the owning platform crate exports).
///
/// # Errors
/// [`GraphError::Invalid`] when `id_column` is not a qualified `table.column` name.
pub fn shared_project_ids_of(id_column: &str) -> Result<String, GraphError> {
    if !is_row_id(id_column)
        || id_column
            .split_once('.')
            .is_some_and(|(table, _)| table == SHARED_IDS_ALIAS)
    {
        return Err(GraphError::Invalid(format!(
            "`{id_column}` is not a valid row id column"
        )));
    }
    Ok(format!(
        "(SELECT {SHARED_IDS_ALIAS}.shared_project_ids FROM graph.entity {SHARED_IDS_ALIAS} \
         WHERE {SHARED_IDS_ALIAS}.id = {id_column})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;
    use uuid::Uuid;

    #[test]
    fn the_shared_project_ids_subquery_takes_only_a_qualified_column() {
        let sql = shared_project_ids_of("m.id").unwrap();
        assert!(sql.contains("graph.entity"), "{sql}");
        assert!(sql.ends_with("= m.id)"), "{sql}");
        for bad in ["", "id", "m.id; drop table x", "graph_shared_entity.id"] {
            assert!(
                matches!(shared_project_ids_of(bad), Err(GraphError::Invalid(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn only_the_exact_shared_alias_is_refused_not_a_longer_table_name() {
        assert!(shared_project_ids_of("graph_shared_entity_rows.id").is_ok());
    }

    #[rstest]
    #[case("")]
    #[case("E")]
    #[case("e.id")]
    #[case("e; drop table x")]
    fn a_bad_alias_is_rejected(#[case] alias: &str) {
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        let p = Principal::system();
        assert!(matches!(
            push_visible(&mut qb, &p, alias, Visible::Content),
            Err(GraphError::Invalid(_))
        ));
    }

    #[test]
    fn a_member_predicate_binds_the_role_the_principals_and_the_classes() {
        use wrapt_core::principal::{PrincipalKind, Role};
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        let p = Principal::new(
            wrapt_core::id::UserId::from_uuid(Uuid::nil()),
            Role::Member,
            PrincipalKind::Session,
        );
        push_visible(&mut qb, &p, "e", Visible::Content).unwrap();
        assert_eq!(
            qb.sql().as_str(),
            "select (((e.visibility = 'org' and not $1) or e.acl_principals && $2::uuid[]) \
             and (e.data_class is null or e.data_class = any($3::text[])) \
             and e.data_classes <@ $4::text[])"
        );
    }

    #[test]
    fn push_readable_wraps_the_visibility_predicate_in_an_exists_over_live_rows() {
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        push_readable(&mut qb, &Principal::system(), "c.subject_id").unwrap();
        let sql = qb.sql().as_str().to_owned();
        assert!(
            sql.starts_with(
                "select (exists (select 1 from graph.entity graph_readable_entity where \
                 graph_readable_entity.id = c.subject_id and graph_readable_entity.state in \
                 ('active', 'archived') and "
            ) && sql.ends_with("))"),
            "{sql}"
        );
    }

    #[test]
    fn push_readable_refuses_the_inner_alias_and_bare_columns() {
        for bad in ["id", "graph_readable_entity.id", "x.id; drop table y"] {
            let mut qb = QueryBuilder::<Postgres>::new("select ");
            assert!(
                push_readable(&mut qb, &Principal::system(), bad).is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn the_readable_join_is_a_left_join_on_the_subject_column() {
        let mut qb = QueryBuilder::<Postgres>::new("select 1 from shell.inbox_item i");
        push_readable_join(&mut qb, "i.subject_id", "e").unwrap();
        assert_eq!(
            qb.sql().as_str(),
            "select 1 from shell.inbox_item i LEFT JOIN graph.entity e ON e.id = i.subject_id"
        );
    }

    #[test]
    fn the_readable_predicate_is_the_lifecycle_filter_and_the_visibility_predicate() {
        use wrapt_core::principal::{PrincipalKind, Role};
        let p = Principal::new(
            wrapt_core::id::UserId::from_uuid(Uuid::nil()),
            Role::Member,
            PrincipalKind::Session,
        );
        let mut qb = QueryBuilder::<Postgres>::new("");
        push_readable_on(&mut qb, &p, "e").unwrap();
        let mut inner = QueryBuilder::<Postgres>::new("");
        push_visible(&mut inner, &p, "e", Visible::Content).unwrap();
        assert_eq!(
            qb.sql().as_str(),
            format!(
                "(e.state in ('active', 'archived') and {})",
                inner.sql().as_str()
            )
        );
        // the same terms `push_readable` puts inside its EXISTS
        let mut exists = QueryBuilder::<Postgres>::new("");
        push_readable(&mut exists, &p, "x.id").unwrap();
        assert!(exists.sql().as_str().contains(&format!(
            "state in ('active', 'archived') and {}",
            inner.sql().as_str().replace("e.", "graph_readable_entity.")
        )));
    }

    #[test]
    fn the_readable_join_refuses_bad_aliases_and_columns() {
        for (col, alias) in [
            ("id", "e"),
            ("i.subject_id", "E"),
            ("i.subject_id", "e; drop table x"),
            ("i.subject_id", ""),
            ("graph_readable_entity.id", "e"),
            ("i.id; x", "e"),
        ] {
            let mut qb = QueryBuilder::<Postgres>::new("");
            assert!(
                push_readable_join(&mut qb, col, alias).is_err(),
                "{col} {alias}"
            );
        }
        let mut qb = QueryBuilder::<Postgres>::new("");
        assert!(push_readable_on(&mut qb, &Principal::system(), "E").is_err());
    }

    fn linked(row_id: &str, kind: &str, direction: LinkDirection) -> Result<String, GraphError> {
        let registry = GraphRegistry::builder().build().unwrap();
        let mut qb = QueryBuilder::<Postgres>::new("select ");
        linked_to(&mut qb, &registry, row_id, kind, Uuid::nil(), direction)?;
        Ok(qb.sql().as_str().to_owned())
    }

    #[rstest]
    #[case("id", false)]
    #[case("w.id", true)]
    #[case("l.id", true)]
    #[case("graph_link_probe.id", false)]
    #[case("_t.row_id", true)]
    #[case("", false)]
    #[case("W.id", false)]
    #[case("w.", false)]
    #[case(".id", false)]
    #[case("a.b.c", false)]
    #[case("w.id; drop table x", false)]
    #[case("w.id)", false)]
    #[case("w id", false)]
    #[case("1w.id", false)]
    fn row_id_shapes(#[case] row_id: &str, #[case] ok: bool) {
        assert_eq!(
            linked(row_id, "about", LinkDirection::Out).is_ok(),
            ok,
            "{row_id}"
        );
    }

    #[test]
    fn one_arm_for_a_directed_kind_two_for_both_or_symmetric() {
        let arm = |select: &str, side: &str, k: &str, v: &str| {
            format!(
                "select graph_link_probe.{select} from graph.link graph_link_probe where graph_link_probe.{side} = ${k} and graph_link_probe.kind = ${v}"
            )
        };
        assert_eq!(
            linked("w.id", "about", LinkDirection::Out).unwrap(),
            format!("select (w.id in ({}))", arm("from_id", "to_id", "1", "2"))
        );
        assert_eq!(
            linked("w.id", "about", LinkDirection::In).unwrap(),
            format!("select (w.id in ({}))", arm("to_id", "from_id", "1", "2"))
        );
        let both = format!(
            "select (w.id in ({} union all {}))",
            arm("from_id", "to_id", "1", "2"),
            arm("to_id", "from_id", "3", "4")
        );
        assert_eq!(linked("w.id", "about", LinkDirection::Both).unwrap(), both);
        // a symmetric kind matches either way whatever the direction
        assert_eq!(
            linked("w.id", "relates_to", LinkDirection::Out).unwrap(),
            both
        );
    }

    #[test]
    fn an_unregistered_kind_is_an_error() {
        assert!(matches!(
            linked("w.id", "nope", LinkDirection::Out),
            Err(GraphError::Invalid(_))
        ));
    }
}
