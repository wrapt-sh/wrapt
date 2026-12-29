//! The visibility rule as a SQL fragment (ADR-0009, plan D3).
//!
//! The fragment is a list of text and bind parts so this crate needs no database type;
//! `wrapt_db::fragment::push` pushes it onto a sqlx query. With `A` the alias, the text is
//! stable and is
//!
//! ```text
//! (((A.visibility = 'org' and not $guest) or A.acl_principals && $ids::uuid[])
//!  [and A.<col> = any($readable_modules::text[])]              -- Column term, scoped principal
//!  [and A.id = any($ids::uuid[])]                               -- limited agent, Fixed(m), m limited
//!  [and (A.<col> <> all($limited_modules::text[]) or A.id = any($ids::uuid[]))]  -- limited agent, Column
//!  [and (A.data_class is null or A.data_class = any($classes::text[]))])  -- Content
//! ```
//!
//! A system principal gets `(true)`; `ModuleTerm::Fixed(m)` with `m` not readable gets `(false)`.
//!
//! # The crm/directory group (ADR-0126 section 9, DR5a)
//!
//! `directory` rows are opened by `crm:*` scopes as well as `directory:*` ones
//! ([`scope_sources`](wrapt_core::principal::scope_sources)): the Column list of readable modules
//! names `directory` for both, `Fixed("directory")` is readable through either, and a project
//! where `crm` is off is off for `directory` rows too. A `crm` row is never opened by a
//! `directory` scope. A resource limit on `crm` entries limits `directory` too and the reverse
//! ([`limit_peers`](wrapt_core::principal::limit_peers)).
//!
//! That is the rule for a contact whose openers are not known. [`ModuleTerm::Sourced`] is the
//! full one, for a table with `openers text[]` ([`Opener`](wrapt_core::principal::Opener)): the row
//! passes when one opener's plugin is on, its module is readable and on in the row's project,
//! and, for the content, its class is held. In place of the module, module-off and class terms the
//! text is, with `O` the column:
//!
//! ```text
//! and exists (select 1 from unnest(A.O) o(e)
//!   where split_part(o.e, '/', 1) <> all($plugins_off::text[])       -- and '' unless an administrator in person
//!   [and split_part(o.e, '/', 2) = any($readable_modules::text[])]   -- scoped, without directory:read
//!   [and not exists (select 1 from unnest($off_modules::text[], $off_projects::uuid[]) x(m, p)
//!                    where x.p = A.C and x.m in (split_part(o.e, '/', 2), 'directory'))]
//!   [and split_part(o.e, '/', 3) = any($classes_and_empty::text[])]) -- Content
//!   [and A.data_classes <@ $classes::text[]]                         -- several classes per row
//! ```
//!
//! # Projects (ADR-0112)
//!
//! The `*_in_project` functions add a **project term** and a **module-off term** after the limit
//! terms, from the principal's [`ProjectSet`](wrapt_core::principal::ProjectSet) and
//! `modules_off`, and the table's [`ProjectTerm`]. The functions without the suffix are the same
//! with [`ProjectTerm::None`]. For a `ProjectSet::Unscoped` principal (isolation off) no project
//! text is ever emitted, so the fragment is byte-identical to the pre-project one (golden test
//! `tests/legacy_golden.rs`). With `A` the alias and `C` the project column:
//!
//! ```text
//! List,  PerProject own table          and A.C = any($project_ids::uuid[])
//! List,  Optional own table            and (A.C = any($project_ids::uuid[]) or A.C is null)
//! List,  mixed table                   and (A.C = any($project_ids::uuid[])
//!                                           or (A.C is null and A.<module> = any($workspace_level::text[])))
//! All,   PerProject own table          and A.C is not null
//! All,   Optional own table            (nothing)
//! All,   mixed table                   and (A.C is not null or A.<module> = any($workspace_level::text[]))
//! off pairs, own table of module m     and A.C <> all($off_projects_of_m::uuid[])
//!                                      (Optional: and (A.C is null or A.C <> all(...)))
//! off pairs, mixed table               and not exists (select 1 from unnest($off_modules::text[], $off_projects::uuid[]) o(m, p)
//!                                                      where o.p = A.C and o.m = A.<module>)
//! ```
//!
//! A table with a shared column ([`ProjectTerm::shareable`], [`ProjectTerm::shared`], PJ4S) wraps
//! the home terms: `and ((home terms) or A.S && $on_ids)` for `List` (`$on_ids` is the caller's
//! projects minus those the module is off in), `or cardinality(A.S) > 0` (or the same `exists`
//! over the non-off projects) for `All`; a mixed table adds `A.<module> = any($shareable)` to the
//! shared arm. Tables and principals without it emit the text above, unchanged.
//!
//! A `PerProject` row with no project is therefore invisible to everyone but the system principal,
//! also to workspace admins (`All`). A mixed table with no workspace-level module behaves as a
//! `PerProject` one.

use uuid::Uuid;
use wrapt_core::principal::{
    MODULES, Principal, ProjectScope, ProjectSet, SOURCED_MODULES, ScopeLevel, scope_sources,
};

use crate::decision::{
    CRM, Visible, effective_classes, is_admin_in_person, is_system, module_readable, resource_limit,
};
use crate::error::AuthzError;
use wrapt_core::principal::DataClassSet;
use wrapt_core::principal::Role;

/// A value bound into a [`SqlFragment`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlValue {
    /// A boolean.
    Bool(bool),
    /// A `uuid[]`.
    UuidArray(Vec<Uuid>),
    /// A `text[]`.
    TextArray(Vec<String>),
}

/// One piece of a fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqlPart {
    /// SQL text.
    Sql(String),
    /// A bound parameter.
    Bind(SqlValue),
}

/// A SQL fragment as parts: text and binds, in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SqlFragment {
    parts: Vec<SqlPart>,
}

impl SqlFragment {
    /// The parts, in order.
    #[must_use]
    pub fn parts(&self) -> &[SqlPart] {
        &self.parts
    }

    /// The text with `$1…$n` for each bind, for tests and logs.
    #[must_use]
    pub fn sql_with_placeholders(&self) -> String {
        let mut out = String::new();
        let mut n = 0;
        for part in &self.parts {
            match part {
                SqlPart::Sql(s) => out.push_str(s),
                SqlPart::Bind(_) => {
                    n += 1;
                    out.push('$');
                    out.push_str(&n.to_string());
                }
            }
        }
        out
    }

    fn sql(&mut self, s: impl Into<String>) {
        self.parts.push(SqlPart::Sql(s.into()));
    }

    fn bind(&mut self, v: SqlValue) {
        self.parts.push(SqlPart::Bind(v));
    }
}

/// How the predicate learns the row's module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModuleTerm<'a> {
    /// The table is one module's own: nothing is added when readable, `(false)` otherwise.
    Fixed(&'a str),
    /// The table holds rows of several modules (`graph.entity`): a scoped principal adds
    /// `alias.<column> = any(readable modules)`.
    Column(&'a str),
    /// [`ModuleTerm::Column`] for a table that also holds contacts (`graph.entity`,
    /// `search.document`): a row of module `directory` with a list in `openers` is judged by its
    /// openers, the rule of [`contact_visible`](crate::contact_visible). Every other row, and
    /// every row while [`Principal::sources_off`] is not known, gets the text of `Column`.
    Sourced {
        /// The column of the row's module.
        module: &'a str,
        /// The column of the openers (`text[]`, null for a row that was not told them yet).
        openers: &'a str,
    },
}

impl<'a> ModuleTerm<'a> {
    /// The term of the rows that are not judged by their openers.
    const fn rules(self) -> ModuleTerm<'a> {
        match self {
            Self::Sourced { module, .. } => ModuleTerm::Column(module),
            other => other,
        }
    }

    /// Whether every column the term names is an identifier.
    fn columns_ok(self) -> bool {
        match self {
            Self::Fixed(_) => true,
            Self::Column(c) => is_identifier(c),
            Self::Sourced { module, openers } => is_identifier(module) && is_identifier(openers),
        }
    }
}

/// How the predicate learns where the row's project is kept (ADR-0112 "Authorization").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProjectTerm<'a> {
    /// The table has no project column: no project term (the legacy fragment).
    #[default]
    None,
    /// The table is one module's own and has a project column `column`; `scope` is the module's
    /// [`ProjectScope`]: only `Optional` gets the `is null` arm. With [`ModuleTerm::Column`] the
    /// table is treated as mixed with no workspace-level module.
    Own {
        /// The project column, usually `project_id`.
        column: &'a str,
        /// The module's declared scope.
        scope: ProjectScope,
        /// The column of the other projects the row is shared with (`uuid[]`), set by
        /// [`ProjectTerm::shareable`]: it adds the shared arm.
        shared: Option<&'a str>,
    },
    /// The table holds rows of several modules (`graph.entity`, `search.document`): a null project
    /// passes only for rows whose module is in `workspace_level`.
    Mixed {
        /// The project column, usually `project_id`.
        column: &'a str,
        /// The module ids whose rows may have no project (workspace-level entity types).
        workspace_level: &'a [&'a str],
        /// The shared-projects column and the modules whose rows may be shared
        /// ([`ProjectTerm::shared`]); `None` adds no shared arm.
        shared: Option<(&'a str, &'a [&'a str])>,
    },
}

impl<'a> ProjectTerm<'a> {
    /// A project term for one module's own table.
    #[must_use]
    pub const fn own(column: &'a str, scope: ProjectScope) -> Self {
        Self::Own {
            column,
            scope,
            shared: None,
        }
    }

    /// A project term for one module's own table whose rows have a home project in `column` and
    /// may be shared with other projects listed in `shared_column` (a `uuid[]`, PJ4S). The scope
    /// is [`ProjectScope::PerProjectShareable`]. For a `List` set the term is
    /// `((A.col = any($ids) and home-not-off) or A.shared && $on_ids)`, where `$on_ids` is the
    /// caller's projects minus those the module is switched off in; for `All` the home term is
    /// kept and `or (some shared project has the module on)` is added.
    #[must_use]
    pub const fn shareable(column: &'a str, shared_column: &'a str) -> Self {
        Self::Own {
            column,
            scope: ProjectScope::PerProjectShareable,
            shared: Some(shared_column),
        }
    }

    /// This mixed term with a shared arm: rows of `modules` may be shared with the projects in
    /// `shared_column` (`graph.entity`, `search.document`). Rows of any other module are judged by
    /// the home project alone. A no-op on an own-table term (use [`ProjectTerm::shareable`]).
    #[must_use]
    pub const fn shared(self, shared_column: &'a str, modules: &'a [&'a str]) -> Self {
        match self {
            Self::Mixed {
                column,
                workspace_level,
                ..
            } => Self::Mixed {
                column,
                workspace_level,
                shared: Some((shared_column, modules)),
            },
            other => other,
        }
    }

    /// A project term for a mixed table.
    #[must_use]
    pub const fn mixed(column: &'a str, workspace_level: &'a [&'a str]) -> Self {
        Self::Mixed {
            column,
            workspace_level,
            shared: None,
        }
    }

    /// The project column, `None` for [`ProjectTerm::None`].
    #[must_use]
    pub const fn column(self) -> Option<&'a str> {
        match self {
            Self::None => None,
            Self::Own { column, .. } | Self::Mixed { column, .. } => Some(column),
        }
    }

    /// The shared-projects column and the modules it applies to (`None` for an own-table term:
    /// every row of the table), `None` when the term has no shared arm.
    const fn shared_arm(self) -> Option<(&'a str, Option<&'a [&'a str]>)> {
        match self {
            Self::Own {
                shared: Some(c), ..
            } => Some((c, None)),
            Self::Mixed {
                shared: Some((c, m)),
                ..
            } => Some((c, Some(m))),
            _ => None,
        }
    }
}

/// What the table looks like to the project terms, once [`ProjectTerm`] and [`ModuleTerm`] are
/// combined.
#[derive(Clone, Copy)]
enum Shape<'a> {
    /// One module's rows: its name and scope.
    Own(&'a str, ProjectScope),
    /// Several modules' rows: the module column and the workspace-level modules.
    Mixed(&'a str, &'a [&'a str]),
}

fn shape<'a>(module: ModuleTerm<'a>, project: ProjectTerm<'a>) -> Option<Shape<'a>> {
    match (project, module.rules()) {
        (ProjectTerm::None, _) => None,
        (ProjectTerm::Own { scope, .. }, ModuleTerm::Fixed(m)) => Some(Shape::Own(m, scope)),
        (ProjectTerm::Own { .. }, ModuleTerm::Column(c)) => Some(Shape::Mixed(c, &[])),
        // `rules` never gives it
        (_, ModuleTerm::Sourced { .. }) => None,
        (
            ProjectTerm::Mixed {
                workspace_level, ..
            },
            ModuleTerm::Column(c),
        ) => Some(Shape::Mixed(c, workspace_level)),
        (
            ProjectTerm::Mixed {
                workspace_level, ..
            },
            ModuleTerm::Fixed(m),
        ) => {
            let scope = if workspace_level.contains(&m) {
                ProjectScope::Optional
            } else {
                ProjectScope::PerProject
            };
            Some(Shape::Own(m, scope))
        }
    }
}

fn texts(v: &[&str]) -> SqlValue {
    SqlValue::TextArray(v.iter().map(|s| (*s).to_owned()).collect())
}

/// The project term (membership and null arm) and the module-off term. Emits nothing for an
/// `Unscoped` principal or when the table has no project column. With a shared arm
/// ([`ProjectTerm::shareable`], [`ProjectTerm::shared`]) the home terms are wrapped:
/// ` and ((home terms) or shared arm)`; a table or principal with no shared arm gets the home
/// terms exactly as before.
fn push_project_terms(
    f: &mut SqlFragment,
    p: &Principal,
    alias: &str,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
    with_off: bool,
) {
    let (Some(_), Some(shape)) = (project.column(), shape(module, project)) else {
        return;
    };
    if !p.projects.is_scoped() {
        return;
    }
    let Some((shared_col, shared_modules)) = project.shared_arm().filter(|_| with_off) else {
        push_home_terms(f, p, alias, project, &shape, with_off);
        return;
    };
    let mut home = SqlFragment::default();
    push_home_terms(&mut home, p, alias, project, &shape, with_off);
    let Some(SqlPart::Sql(first)) = home.parts.first_mut() else {
        // the home arm admits every row (an `All` principal on an optional table)
        return;
    };
    *first = first.strip_prefix(" and ").unwrap_or(first).to_owned();
    // the modules the shared arm is conditioned on and the projects they are switched off in
    let modules_of_arm: Vec<&str> = match (&shape, shared_modules) {
        (Shape::Own(m, _), _) => std::iter::once(*m)
            .chain(scope_sources(m).iter().copied())
            .collect(),
        (Shape::Mixed(..), Some(mods)) => mods.to_vec(),
        (Shape::Mixed(..), None) => Vec::new(),
    };
    let off: Vec<Uuid> = p
        .modules_off
        .iter()
        .filter(|o| modules_of_arm.contains(&o.module.as_str()))
        .map(|o| o.project)
        .collect();
    let shared = format!("{alias}.{shared_col}");
    let mut arm = SqlFragment::default();
    match &p.projects {
        ProjectSet::List(ids) => {
            let on: Vec<Uuid> = ids.iter().copied().filter(|i| !off.contains(i)).collect();
            if on.is_empty() {
                // nothing to share into: the home arm alone, as before
                push_home_terms(f, p, alias, project, &shape, with_off);
                return;
            }
            arm.sql(format!("{shared} && "));
            arm.bind(SqlValue::UuidArray(on));
            arm.sql("::uuid[]");
        }
        ProjectSet::All => {
            if off.is_empty() {
                arm.sql(format!("cardinality({shared}) > 0"));
            } else {
                arm.sql(format!(
                    "exists (select 1 from unnest({shared}) s(p) where s.p <> all("
                ));
                arm.bind(SqlValue::UuidArray(off));
                arm.sql("::uuid[]))");
            }
        }
        ProjectSet::Unscoped => return,
    }
    f.sql(" and ((");
    f.parts.extend(home.parts);
    f.sql(")");
    f.sql(" or ");
    if let Shape::Mixed(mc, _) = &shape {
        f.sql(format!("({alias}.{mc} = any("));
        f.bind(texts(&modules_of_arm));
        f.sql("::text[]) and ");
        f.parts.extend(arm.parts);
        f.sql(")");
    } else {
        f.parts.extend(arm.parts);
    }
    f.sql(")");
}

/// The home-project terms: membership (with the null arm) and the module-off term.
fn push_home_terms(
    f: &mut SqlFragment,
    p: &Principal,
    alias: &str,
    project: ProjectTerm<'_>,
    shape: &Shape<'_>,
    with_off: bool,
) {
    let Some(col) = project.column() else {
        return;
    };
    let shape = *shape;
    let col = format!("{alias}.{col}");
    // A mixed table with no workspace-level module is matched as a per-project table below.
    match (&p.projects, &shape) {
        (ProjectSet::Unscoped, _) => {}
        (ProjectSet::All, Shape::Own(_, scope)) => {
            if scope.is_per_project() {
                f.sql(format!(" and {col} is not null"));
            }
        }
        (ProjectSet::All, Shape::Mixed(_, [])) => f.sql(format!(" and {col} is not null")),
        (ProjectSet::All, Shape::Mixed(mc, wl)) => {
            f.sql(format!(" and ({col} is not null or {alias}.{mc} = any("));
            f.bind(texts(wl));
            f.sql("::text[]))");
        }
        (ProjectSet::List(ids), Shape::Own(_, scope)) => {
            if scope.is_per_project() {
                f.sql(format!(" and {col} = any("));
                f.bind(SqlValue::UuidArray(ids.clone()));
                f.sql("::uuid[])");
            } else {
                f.sql(format!(" and ({col} = any("));
                f.bind(SqlValue::UuidArray(ids.clone()));
                f.sql(format!("::uuid[]) or {col} is null)"));
            }
        }
        (ProjectSet::List(ids), Shape::Mixed(_, [])) => {
            f.sql(format!(" and {col} = any("));
            f.bind(SqlValue::UuidArray(ids.clone()));
            f.sql("::uuid[])");
        }
        (ProjectSet::List(ids), Shape::Mixed(mc, wl)) => {
            f.sql(format!(" and ({col} = any("));
            f.bind(SqlValue::UuidArray(ids.clone()));
            f.sql(format!(
                "::uuid[]) or ({col} is null and {alias}.{mc} = any("
            ));
            f.bind(texts(wl));
            f.sql("::text[])))");
        }
    }
    if !with_off || p.modules_off.is_empty() {
        return;
    }
    match shape {
        Shape::Own(m, scope) => {
            // a module off for the modules whose scope also opens it counts (the crm/directory group)
            let off: Vec<_> = p
                .modules_off
                .iter()
                .filter(|o| o.module == m || scope_sources(m).contains(&o.module.as_str()))
                .map(|o| o.project)
                .collect();
            if off.is_empty() {
                return;
            }
            if scope.is_per_project() {
                f.sql(format!(" and {col} <> all("));
            } else {
                f.sql(format!(" and ({col} is null or {col} <> all("));
            }
            f.bind(SqlValue::UuidArray(off));
            f.sql(if scope.is_per_project() {
                "::uuid[])"
            } else {
                "::uuid[]))"
            });
        }
        Shape::Mixed(mc, _) => {
            f.sql(" and not exists (select 1 from unnest(");
            f.bind(SqlValue::TextArray(
                p.modules_off.iter().map(|o| o.module.clone()).collect(),
            ));
            f.sql("::text[], ");
            f.bind(SqlValue::UuidArray(
                p.modules_off.iter().map(|o| o.project).collect(),
            ));
            // a row of a sourced module (`directory`) is also off where a module whose scope
            // opens it (`crm`) is off; the text is unchanged when no such pair exists
            let mut extra = String::new();
            for row_module in SOURCED_MODULES {
                for source in scope_sources(row_module) {
                    if p.modules_off.iter().any(|o| o.module == *source) {
                        extra.push_str(&format!(
                            " or ({alias}.{mc} = '{row_module}' and o.m = '{source}')"
                        ));
                    }
                }
            }
            if extra.is_empty() {
                f.sql(format!(
                    "::uuid[]) o(m, p) where o.p = {col} and o.m = {alias}.{mc})"
                ));
            } else {
                f.sql(format!(
                    "::uuid[]) o(m, p) where o.p = {col} and (o.m = {alias}.{mc}{extra}))"
                ));
            }
        }
    }
}

fn is_identifier(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// The modules whose rows `p`'s scopes open for reading: a granted module, and a module that a
/// granted module also opens (`directory` through `crm:read`, [`scope_sources`]).
fn readable_modules(p: &Principal) -> Vec<String> {
    let Some(scopes) = &p.scopes else {
        return Vec::new();
    };
    MODULES
        .iter()
        .copied()
        .chain(wrapt_core::principal::registered_plugin_modules())
        .filter(|m| scopes.opens_module(m, ScopeLevel::Read))
        .map(str::to_owned)
        .collect()
}

/// The modules `p`'s scopes name at `read` or higher, with no group widening: what the module of
/// an opener is compared with ([`ModuleTerm::Sourced`]).
fn source_modules(p: &Principal) -> Vec<String> {
    let Some(scopes) = &p.scopes else {
        return Vec::new();
    };
    MODULES
        .iter()
        .copied()
        .chain(wrapt_core::principal::registered_plugin_modules())
        .filter(|m| scopes.grants_module_named(m, ScopeLevel::Read))
        .map(str::to_owned)
        .collect()
}

/// How the data-class term of the Content level reads the row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ClassTerm {
    /// No data-class term (the Existence level).
    None,
    /// One class per row: `A.data_class is null or A.data_class = any(classes)`.
    Single,
    /// Several classes per row: `A.data_classes <@ classes` (an empty array passes).
    Multi,
    /// Both columns of an entity-shaped row (`graph.entity`, `events.activity`): the single-class
    /// term followed by `and A.data_classes <@ classes`, so a row is safe even when the primary
    /// class and the set disagree.
    SingleAndSet,
}

/// The visibility predicate of `p` over the row aliased `alias`, as a fragment.
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias` or the column is not `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate(
    p: &Principal,
    alias: &str,
    level: Visible,
    module: ModuleTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    visibility_predicate_in_project(p, alias, level, module, ProjectTerm::None)
}

/// [`visibility_predicate`] with the project and module-off terms of `project` (ADR-0112).
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias`, the module column or the project column is not
/// `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate_in_project(
    p: &Principal,
    alias: &str,
    level: Visible,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    let class = match level {
        Visible::Existence => ClassTerm::None,
        Visible::Content => ClassTerm::Single,
    };
    build(p, alias, "id", class, module, project)
}

/// The Content-level visibility predicate for a row that carries several data classes
/// (`A.data_classes text[]`), such as a search document of an entity (ADR-0011 §3).
///
/// The text is [`visibility_predicate`]'s Content-level text with two differences: the data-class
/// term is `A.data_classes <@ $classes::text[]` (every class of the document must be among the
/// principal's effective classes; an empty array passes), and the limit of an agent compares
/// `A.<id_column>` (the id of the entity the row stands for) instead of `A.id`.
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias`, `id_column` or the module column is not
/// `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate_multi(
    p: &Principal,
    alias: &str,
    id_column: &str,
    module: ModuleTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    visibility_predicate_multi_in_project(p, alias, id_column, module, ProjectTerm::None)
}

/// [`visibility_predicate_multi`] with the project and module-off terms of `project` (ADR-0112).
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when an identifier is not `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate_multi_in_project(
    p: &Principal,
    alias: &str,
    id_column: &str,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    build(p, alias, id_column, ClassTerm::Multi, module, project)
}

/// The Content-level visibility predicate for a row that carries both `A.data_class` (the primary
/// class) and `A.data_classes text[]` (the full set): `graph.entity` and `events.activity`
/// (multi-class entities, ADR-0009).
///
/// `Visible::Existence` is exactly [`visibility_predicate`]'s Existence text. `Visible::Content`
/// is exactly [`visibility_predicate`]'s Content text with ` and A.data_classes <@ $classes::text[]`
/// appended inside the final closing parenthesis, so both class terms must hold: a row written by
/// a binary that only knows the primary class is judged as before, and a stale set can only
/// over-restrict. A system principal gets `(true)`; `ModuleTerm::Fixed(m)` with `m` not readable
/// gets `(false)`.
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias` or the module column is not
/// `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate_classes(
    p: &Principal,
    alias: &str,
    level: Visible,
    module: ModuleTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    visibility_predicate_classes_in_project(p, alias, level, module, ProjectTerm::None)
}

/// [`visibility_predicate_classes`] with the project and module-off terms of `project`
/// (ADR-0112).
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when an identifier is not `[a-z_][a-z0-9_]*`.
pub fn visibility_predicate_classes_in_project(
    p: &Principal,
    alias: &str,
    level: Visible,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    let class = match level {
        Visible::Existence => ClassTerm::None,
        Visible::Content => ClassTerm::SingleAndSet,
    };
    build(p, alias, "id", class, module, project)
}

/// The project and module-off terms of `project` alone (ADR-0112), for a module whose own rule
/// ORs extra read paths into the platform predicate (Meetings' guest branch) and must still wrap
/// the whole expression in them: `(A) AND (B)` where `(A)` is a visibility predicate built
/// without a project term. `(true)` for a system principal, for an `Unscoped` principal and for
/// a table with no project column, exactly like the terms inside [`visibility_predicate_in_project`].
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias`, the module column or the project column is not
/// `[a-z_][a-z0-9_]*`.
pub fn project_predicate(
    p: &Principal,
    alias: &str,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    if !is_identifier(alias) || project.column().is_some_and(|c| !is_identifier(c)) {
        return Err(AuthzError::InvalidIdentifier);
    }
    if !module.columns_ok() {
        return Err(AuthzError::InvalidIdentifier);
    }
    let mut f = SqlFragment::default();
    f.sql("(true");
    if !is_system(p) {
        push_project_terms(&mut f, p, alias, module, project, true);
    }
    f.sql(")");
    Ok(f)
}

/// The principal and class terms of the Content level over a **stored snapshot** row
/// (`A.visibility`, `A.acl_principals`, `A.data_class`, `A.data_classes`), with no module term and
/// no resource-limit term. A system principal gets `(true)`.
///
/// This is only valid ANDed with a live check of every entity the row names (graph's
/// `push_activity_visible`), which carries the module and limit terms: a snapshot stores no module
/// and no entity id of its own that a limit could be compared with.
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias` is not `[a-z_][a-z0-9_]*`.
pub fn snapshot_predicate(p: &Principal, alias: &str) -> Result<SqlFragment, AuthzError> {
    snapshot_predicate_in_project(p, alias, ProjectTerm::None)
}

/// [`snapshot_predicate`] with the project membership term of `project` over the snapshot's own
/// project column (ADR-0112). A snapshot stores no module, so there is no module-off term (the
/// live check of the entities it names carries it), and a mixed [`ProjectTerm`] has no `is null`
/// arm: only an `Optional` own-table term does.
///
/// # Errors
/// [`AuthzError::InvalidIdentifier`] when `alias` or the project column is not
/// `[a-z_][a-z0-9_]*`.
pub fn snapshot_predicate_in_project(
    p: &Principal,
    alias: &str,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    if !is_identifier(alias) || project.column().is_some_and(|c| !is_identifier(c)) {
        return Err(AuthzError::InvalidIdentifier);
    }
    let mut f = SqlFragment::default();
    if is_system(p) {
        f.sql("(true)");
        return Ok(f);
    }
    f.sql("(");
    push_principal_term(&mut f, p, alias);
    let snapshot_project = match project {
        ProjectTerm::Mixed { column, .. } => ProjectTerm::own(column, ProjectScope::PerProject),
        other => other,
    };
    // `Fixed("")` is never in the off list and never workspace-level: membership term only.
    push_project_terms(
        &mut f,
        p,
        alias,
        ModuleTerm::Fixed(""),
        snapshot_project,
        false,
    );
    push_class_terms(&mut f, p, alias, ClassTerm::SingleAndSet);
    f.sql(")");
    Ok(f)
}

/// Whether `p` may read content of every class in `classes`: a system principal always; others
/// when each class is among [`effective_classes`] (held, intersected with the token's `dc:`
/// scopes, minus `secrets` for an agent). The empty set is held by everyone.
#[must_use]
pub fn holds_classes(p: &Principal, classes: DataClassSet) -> bool {
    if is_system(p) {
        return true;
    }
    let held = effective_classes(p);
    classes.iter().all(|c| held.contains(c))
}

fn push_principal_term(f: &mut SqlFragment, p: &Principal, alias: &str) {
    f.sql(format!("(({alias}.visibility = 'org' and not "));
    f.bind(SqlValue::Bool(p.role == Role::Guest));
    f.sql(format!(") or {alias}.acl_principals && "));
    f.bind(SqlValue::UuidArray(p.principal_ids.clone()));
    f.sql("::uuid[])");
}

fn push_class_terms(f: &mut SqlFragment, p: &Principal, alias: &str, class: ClassTerm) {
    let classes = || {
        SqlValue::TextArray(
            effective_classes(p)
                .wire_names()
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )
    };
    if matches!(class, ClassTerm::Single | ClassTerm::SingleAndSet) {
        f.sql(format!(
            " and ({alias}.data_class is null or {alias}.data_class = any("
        ));
        f.bind(classes());
        f.sql("::text[]))");
    }
    if matches!(class, ClassTerm::Multi | ClassTerm::SingleAndSet) {
        f.sql(format!(" and {alias}.data_classes <@ "));
        f.bind(classes());
        f.sql("::text[]");
    }
}

/// The rule of [`contact_visible`](crate::contact_visible) over a row of module `directory` whose
/// openers are in `alias.openers`. `off` holds the plugins that are not enabled.
#[allow(clippy::too_many_arguments)] // the inputs of `build` and what it read from them
fn push_contact_terms(
    f: &mut SqlFragment,
    p: &Principal,
    alias: &str,
    id_column: &str,
    class: ClassTerm,
    openers: &str,
    project: ProjectTerm<'_>,
    off: &[String],
) {
    const DIRECTORY: &str = "directory";
    f.sql("(");
    push_principal_term(f, p, alias);
    if let Some(limit) = resource_limit(p).filter(|l| !l.is_empty())
        && limit.limits(DIRECTORY)
    {
        f.sql(format!(" and {alias}.{id_column} = any("));
        f.bind(SqlValue::UuidArray(limit.ids_for(DIRECTORY)));
        f.sql("::uuid[])");
    }
    // the membership in the row's project; which modules are off there is the opener's question
    push_project_terms(f, p, alias, ModuleTerm::Fixed(DIRECTORY), project, false);
    f.sql(format!(
        " and exists (select 1 from unnest({alias}.{openers}) o(e) where split_part(o.e, '/', 1) <> all("
    ));
    let mut closed = off.to_vec();
    if !is_admin_in_person(p) {
        // the opener that names no plugin
        closed.push(String::new());
    }
    f.bind(SqlValue::TextArray(closed));
    f.sql("::text[])");
    if let Some(scopes) = &p.scopes
        && !scopes.grants_module_named(DIRECTORY, ScopeLevel::Read)
    {
        f.sql(" and split_part(o.e, '/', 2) = any(");
        f.bind(SqlValue::TextArray(source_modules(p)));
        f.sql("::text[])");
    }
    if let Some(col) = project.column()
        && p.projects.is_scoped()
        && !p.modules_off.is_empty()
    {
        f.sql(" and not exists (select 1 from unnest(");
        f.bind(SqlValue::TextArray(
            p.modules_off.iter().map(|o| o.module.clone()).collect(),
        ));
        f.sql("::text[], ");
        f.bind(SqlValue::UuidArray(
            p.modules_off.iter().map(|o| o.project).collect(),
        ));
        f.sql(format!(
            "::uuid[]) x(m, p) where x.p = {alias}.{col} and x.m in (split_part(o.e, '/', 2), '{DIRECTORY}'))"
        ));
    }
    if class != ClassTerm::None {
        f.sql(" and split_part(o.e, '/', 3) = any(");
        f.bind(SqlValue::TextArray(
            std::iter::once("")
                .chain(effective_classes(p).wire_names())
                .map(str::to_owned)
                .collect(),
        ));
        f.sql("::text[])");
    }
    f.sql(")");
    if class == ClassTerm::Multi {
        // a document has the classes of what it says, whatever its openers are
        push_class_terms(f, p, alias, class);
    }
    f.sql(")");
}

fn build(
    p: &Principal,
    alias: &str,
    id_column: &str,
    class: ClassTerm,
    module: ModuleTerm<'_>,
    project: ProjectTerm<'_>,
) -> Result<SqlFragment, AuthzError> {
    if !is_identifier(alias)
        || !is_identifier(id_column)
        || project.column().is_some_and(|c| !is_identifier(c))
    {
        return Err(AuthzError::InvalidIdentifier);
    }
    if !module.columns_ok() {
        return Err(AuthzError::InvalidIdentifier);
    }
    let mut f = SqlFragment::default();
    if is_system(p) {
        f.sql("(true)");
        return Ok(f);
    }
    if let ModuleTerm::Sourced {
        module: mc,
        openers,
    } = module
    {
        let other = build(p, alias, id_column, class, ModuleTerm::Column(mc), project)?;
        let Some(off) = &p.sources_off else {
            return Ok(other);
        };
        f.sql(format!(
            "(case when {alias}.{mc} = 'directory' and {alias}.{openers} is not null then "
        ));
        push_contact_terms(&mut f, p, alias, id_column, class, openers, project, off);
        f.sql(" else ");
        if off.iter().any(|plugin| plugin == CRM) {
            // a contact that was not told its openers follows the CRM, which is off
            f.sql(format!("{alias}.{mc} <> 'directory' and "));
        }
        f.parts.extend(other.parts);
        f.sql(" end)");
        return Ok(f);
    }
    if let ModuleTerm::Fixed(m) = module
        && !module_readable(p, m)
    {
        f.sql("(false)");
        return Ok(f);
    }
    f.sql("(");
    push_principal_term(&mut f, p, alias);
    if let ModuleTerm::Column(c) = module
        && p.scopes.is_some()
    {
        f.sql(format!(" and {alias}.{c} = any("));
        f.bind(SqlValue::TextArray(readable_modules(p)));
        f.sql("::text[])");
    }
    if let Some(limit) = resource_limit(p).filter(|l| !l.is_empty()) {
        match module.rules() {
            ModuleTerm::Fixed(m) if limit.limits(m) => {
                f.sql(format!(" and {alias}.{id_column} = any("));
                f.bind(SqlValue::UuidArray(limit.ids_for(m)));
                f.sql("::uuid[])");
            }
            ModuleTerm::Fixed(_) | ModuleTerm::Sourced { .. } => {}
            ModuleTerm::Column(c) => {
                f.sql(format!(" and ({alias}.{c} <> all("));
                f.bind(SqlValue::TextArray(limit.modules()));
                f.sql(format!("::text[]) or {alias}.{id_column} = any("));
                f.bind(SqlValue::UuidArray(limit.ids()));
                f.sql("::uuid[]))");
            }
        }
    }
    push_project_terms(&mut f, p, alias, module, project, true);
    push_class_terms(&mut f, p, alias, class);
    f.sql(")");
    Ok(f)
}
