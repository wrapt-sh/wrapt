//! Who may see and change a meeting (plan D11, D17, ADR-0045 section 4): the platform rule
//! (`wrapt-authz`) over the ACL columns of the meeting row, plus the three Meetings rules the
//! platform cannot know: a guest reads only meetings they attended, agents write nothing in M0,
//! and some actions belong to the meeting owner.

use std::collections::HashMap;

use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_authz::{
    Action, ModuleTerm, ProjectDecision, ProjectFacts, ProjectScope, ProjectTerm, Reason, Resource,
    Visibility, Visible, decide_in_project, module_readable, project_predicate,
    visibility_predicate, visibility_predicate_in_project,
};
use wrapt_core::Timestamp;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role};
use wrapt_db::{Tx, fragment};
use wrapt_identity::Identity;
use wrapt_meetings_api::dto::{PersonSummary, ProjectChip};
use wrapt_meetings_api::{MODULE, MeetingsError};
use wrapt_projects_api::{
    ProjectChoice, ProjectStatus, ProjectsError, ResolvedProject, resolve_project_or_all,
};

use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::meeting::MeetingRow;

/// The number of `M-41`; anything else is not a meeting key.
pub(crate) fn number_of(key: &str) -> Option<i64> {
    let digits = key.strip_prefix("M-")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// An agent, whatever token it came through.
pub(crate) fn is_agent(p: &Principal) -> bool {
    p.agent.is_some() || p.kind == PrincipalKind::Agent || p.plugin_id.is_some()
}

/// A failed store or platform call as the service reports it: the cause goes to the log.
#[allow(clippy::needless_pass_by_value)] // used as a `map_err` function
pub(crate) fn unavailable(e: impl Into<Failure>) -> MeetingsError {
    let failure: Failure = e.into();
    match failure {
        Failure::Meetings(e) => e,
        other => {
            tracing::warn!(error = %other, "a meetings call failed");
            MeetingsError::Unavailable
        }
    }
}

/// The project term of `meetings.meeting` (ADR-0112, PJ4S): a meeting has one home project in
/// `project_id` and may be shared with other projects listed in `shared_project_ids` (the local
/// mirror of `meetings.meeting_project`); the members of a project it is shared with read it, but
/// only where Meetings is on.
pub(crate) const fn project_term() -> ProjectTerm<'static> {
    ProjectTerm::shareable("project_id", "shared_project_ids")
}

/// Whether the caller reaches the meeting only through a project it is shared with: its home
/// project is not among the caller's projects, or Meetings is switched off there for the caller.
/// Such a reader gets no CRM-derived fields (PJ4S review finding 6): the home project's CRM data
/// is not theirs to see. Always `false` while isolation is off.
pub(crate) fn via_share_only(p: &Principal, row: &MeetingRow) -> bool {
    if !p.projects.is_scoped() {
        return false;
    }
    row.project_id.is_some_and(|home| {
        !p.projects.contains(home)
            || p.modules_off
                .iter()
                .any(|off| off.project == home && off.module == MODULE)
    })
}

/// The SQL twin of `!via_share_only`: pushes ` AND <the meeting `alias` is reached through its
/// home project>`, so a share-only reader cannot learn the home project's CRM data through the
/// company filter. Unscoped: nothing. A list of projects: the home is one of them and Meetings is
/// on there for the caller (a row with no project passes, as `via_share_only` is false for it).
/// All: the home is not a project where Meetings is off for the caller.
pub(crate) fn push_not_share_only(qb: &mut QueryBuilder<Postgres>, p: &Principal, alias: &str) {
    if !p.projects.is_scoped() {
        return;
    }
    let off: Vec<Uuid> = p
        .modules_off
        .iter()
        .filter(|o| o.module == MODULE)
        .map(|o| o.project)
        .collect();
    match &p.projects {
        ProjectSet::List(ids) => {
            let reach: Vec<Uuid> = ids.iter().copied().filter(|id| !off.contains(id)).collect();
            qb.push(format!(
                " AND ({alias}.project_id IS NULL OR {alias}.project_id = ANY("
            ));
            qb.push_bind(reach);
            qb.push("))");
        }
        _ if off.is_empty() => {}
        _ => {
            qb.push(format!(
                " AND ({alias}.project_id IS NULL OR {alias}.project_id <> ALL("
            ));
            qb.push_bind(off);
            qb.push("))");
        }
    }
}

/// Pushes the condition "`alias` is a meeting `p` may read": the platform visibility predicate at
/// content level, or, for a guest, a standard meeting they attended; in both cases inside the
/// project and module-off terms (decision 9 of the PJ4 plan: an attending guest never reads
/// outside their projects or in a project where Meetings is off).
pub(crate) fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), MeetingsError> {
    let module = ModuleTerm::Fixed(MODULE);
    let guest = p.role == Role::Guest && module_readable(p, MODULE);
    if !(guest && p.projects.is_scoped()) {
        // Everyone else, and a guest while isolation is off: the legacy shape, the project terms
        // inside the platform predicate (none at all while isolation is off).
        let predicate =
            visibility_predicate_in_project(p, alias, Visible::Content, module, project_term())
                .map_err(|_| MeetingsError::Unavailable)?;
        qb.push("(");
        fragment::push(qb, &predicate);
        if guest {
            push_attended(qb, p, alias);
        }
        qb.push(")");
        return Ok(());
    }
    let platform = visibility_predicate(p, alias, Visible::Content, module)
        .map_err(|_| MeetingsError::Unavailable)?;
    let project = project_predicate(p, alias, module, project_term())
        .map_err(|_| MeetingsError::Unavailable)?;
    qb.push("((");
    fragment::push(qb, &platform);
    push_attended(qb, p, alias);
    qb.push(") AND ");
    fragment::push(qb, &project);
    qb.push(")");
    Ok(())
}

/// ` OR <a standard meeting the guest attended>`.
fn push_attended(qb: &mut QueryBuilder<Postgres>, p: &Principal, alias: &str) {
    qb.push(format!(
        " OR ({alias}.visibility = 'org' AND {alias}.data_class IS NULL AND EXISTS \
         (SELECT 1 FROM meetings.participant gp WHERE gp.meeting_id = {alias}.id \
          AND gp.attended AND gp.user_id = "
    ));
    qb.push_bind(p.user_id.as_uuid());
    qb.push("))");
}

/// Loads the meeting `key` when the caller may read it; a missing, merged or unreadable meeting
/// is `NotFound`. `lock` takes the row lock for a write.
pub(crate) async fn load_visible(
    tx: &mut Tx,
    p: &Principal,
    key: &str,
    lock: bool,
) -> Result<MeetingRow, MeetingsError> {
    let number = number_of(key).ok_or(MeetingsError::NotFound)?;
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT m.* FROM meetings.meeting m WHERE m.merged_into IS NULL AND m.deleted_at IS NULL \
         AND m.number = ",
    );
    qb.push_bind(number);
    qb.push(" AND ");
    push_visible(&mut qb, p, "m")?;
    if lock {
        qb.push(" FOR UPDATE OF m");
    }
    let row: Option<MeetingRow> = qb
        .build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    row.ok_or(MeetingsError::NotFound)
}

// ---- the project of a request (ADR-0112) -------------------------------------------------------

/// What a request's `project` resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectFilter {
    /// No project condition: isolation is off, or `project=all` (the predicate still applies).
    Any,
    /// Only the meetings of this project.
    One(Uuid),
}

fn project_error(e: ProjectsError) -> MeetingsError {
    match e {
        ProjectsError::NotFound => MeetingsError::NotFound,
        ProjectsError::Required => MeetingsError::ProjectRequired,
        ProjectsError::ModuleDisabled => MeetingsError::ProjectModuleDisabled,
        ProjectsError::Archived => MeetingsError::ProjectArchived,
        ProjectsError::Invalid(errors) => MeetingsError::Invalid(errors),
        other => {
            tracing::warn!(error = %other, "the projects registry failed");
            MeetingsError::Unavailable
        }
    }
}

/// Resolves the `project` parameter of a list (`all` allowed) with the caller's principal. While
/// isolation is off nothing is resolved and the parameter is ignored, so nothing changes.
///
/// # Errors
/// `NotFound` for a project the caller does not reach, `ProjectRequired`,
/// `ProjectModuleDisabled`, `Unavailable`.
pub(crate) async fn resolve_filter(
    deps: &MeetingsDeps,
    p: &Principal,
    param: Option<&str>,
) -> Result<ProjectFilter, MeetingsError> {
    if !p.projects.is_scoped() {
        return Ok(ProjectFilter::Any);
    }
    match resolve_project_or_all(deps.projects.as_ref(), p, param, MODULE, false)
        .await
        .map_err(project_error)?
    {
        ProjectChoice::All => Ok(ProjectFilter::Any),
        ProjectChoice::One(r) => Ok(ProjectFilter::One(r.project.id.as_uuid())),
    }
}

/// Resolves a request that works in exactly one project (the recorder): `all` is invalid.
///
/// # Errors
/// As [`resolve_filter`], and `Invalid` for `all`.
pub(crate) async fn resolve_one(
    deps: &MeetingsDeps,
    p: &Principal,
    param: Option<&str>,
) -> Result<ProjectFilter, MeetingsError> {
    if !p.projects.is_scoped() {
        return Ok(ProjectFilter::Any);
    }
    let found: ResolvedProject =
        wrapt_projects_api::resolve_project(deps.projects.as_ref(), p, param, MODULE, false)
            .await
            .map_err(project_error)?;
    Ok(ProjectFilter::One(found.project.id.as_uuid()))
}

/// ` AND (<alias>.project_id = <project> OR <project> = ANY(<alias>.shared_project_ids))` for a
/// single project, nothing otherwise (PJ4S: a project's list holds the meetings shared with it).
/// The project's own module switch was checked when the parameter was resolved.
pub(crate) fn push_project_filter(
    qb: &mut QueryBuilder<Postgres>,
    alias: &str,
    filter: ProjectFilter,
) {
    if let ProjectFilter::One(id) = filter {
        qb.push(format!(" AND ({alias}.project_id = "));
        qb.push_bind(id);
        qb.push(" OR ");
        qb.push_bind(id);
        qb.push(format!(" = ANY({alias}.shared_project_ids))"));
    }
}

/// The project chips of a page of rows, looked up in one registry call. Empty while isolation is
/// off, so the DTOs carry no `project` and look as before.
pub(crate) struct Chips(HashMap<Uuid, ProjectChip>);

impl Chips {
    /// The chips of the projects `ids` name.
    pub(crate) async fn load(
        deps: &MeetingsDeps,
        p: &Principal,
        ids: impl IntoIterator<Item = Option<Uuid>>,
    ) -> Result<Self, MeetingsError> {
        if !p.projects.is_scoped() {
            return Ok(Self(HashMap::new()));
        }
        let mut wanted: Vec<Uuid> = ids.into_iter().flatten().collect();
        // A chip is shown only for a project the caller reaches: a series can sit in a project
        // whose other occurrences the caller never sees.
        wanted.retain(|id| p.projects.contains(*id));
        wanted.sort_unstable();
        wanted.dedup();
        if wanted.is_empty() {
            return Ok(Self(HashMap::new()));
        }
        Self::fetch(deps, wanted).await
    }

    /// The chips for meeting rows: each row's home project (shown whatever the caller reaches,
    /// the row is readable, so "shared from" works) and the projects it is shared with that the
    /// caller reaches. Empty while isolation is off.
    pub(crate) async fn load_meetings<'r>(
        deps: &MeetingsDeps,
        p: &Principal,
        rows: impl IntoIterator<Item = (Option<Uuid>, &'r [Uuid])>,
    ) -> Result<Self, MeetingsError> {
        if !p.projects.is_scoped() {
            return Ok(Self(HashMap::new()));
        }
        let mut wanted: Vec<Uuid> = Vec::new();
        for (home, shared) in rows {
            wanted.extend(home);
            wanted.extend(shared.iter().copied().filter(|id| p.projects.contains(*id)));
        }
        wanted.sort_unstable();
        wanted.dedup();
        Self::fetch(deps, wanted).await
    }

    /// The chips of the projects a row is shared with that the caller reaches, by slug.
    pub(crate) fn shared_of(&self, p: &Principal, shared: &[Uuid]) -> Vec<ProjectChip> {
        let mut chips: Vec<ProjectChip> = shared
            .iter()
            .filter(|id| p.projects.contains(**id))
            .filter_map(|id| self.0.get(id).cloned())
            .collect();
        chips.sort_by(|a, b| a.slug.cmp(&b.slug));
        chips
    }

    async fn fetch(deps: &MeetingsDeps, wanted: Vec<Uuid>) -> Result<Self, MeetingsError> {
        if wanted.is_empty() {
            return Ok(Self(HashMap::new()));
        }
        let found = deps
            .projects
            .find_many(&wanted)
            .await
            .map_err(|_| MeetingsError::Unavailable)?;
        Ok(Self(
            found
                .into_iter()
                .map(|r| {
                    let id = r.project.id.as_uuid();
                    (
                        id,
                        ProjectChip {
                            id,
                            slug: r.project.slug,
                            name: r.project.name,
                        },
                    )
                })
                .collect(),
        ))
    }

    /// The chip of `project`, when known.
    pub(crate) fn of(&self, project: Option<Uuid>) -> Option<ProjectChip> {
        project.and_then(|id| self.0.get(&id).cloned())
    }
}

/// The project facts of a meeting row for [`decide_in_project`] with the archived flag unknown
/// (false): enough to answer "may the caller see and change it" for the screens' capability
/// flags. A write takes [`facts_for`], which also reads the registry.
pub(crate) fn facts_of(row: &MeetingRow) -> ProjectFacts {
    ProjectFacts {
        project: row.project_id,
        scope: ProjectScope::PerProjectShareable,
        archived: false,
        project_admin: false,
        started_run: false,
    }
}

/// [`facts_of`] with the registry's answer on whether the project is archived. Reads the registry
/// only while isolation is on.
///
/// # Errors
/// [`MeetingsError::Unavailable`] when the registry cannot answer.
pub(crate) async fn facts_for(
    deps: &MeetingsDeps,
    p: &Principal,
    row: &MeetingRow,
) -> Result<ProjectFacts, MeetingsError> {
    let mut facts = facts_of(row);
    if let (true, Some(id)) = (p.projects.is_scoped(), row.project_id) {
        let found = deps
            .projects
            .find_many(&[id])
            .await
            .map_err(|_| MeetingsError::Unavailable)?;
        facts.archived = found
            .iter()
            .any(|r| r.project.status == ProjectStatus::Archived);
    }
    Ok(facts)
}

/// The platform decision for `action` on the meeting row, with the project rules of ADR-0112
/// (`decide_in_project`: not a member or Meetings off in the project is `NotFound`, an archived
/// project refuses writes). Exactly the platform `decide` while isolation is off.
pub(crate) fn decision(
    p: &Principal,
    row: &MeetingRow,
    action: Action,
    facts: &ProjectFacts,
) -> ProjectDecision {
    let visibility = Visibility::parse(&row.visibility).unwrap_or(Visibility::Restricted);
    let data_class = row.data_class.as_deref().and_then(|c| c.parse().ok());
    decide_in_project(
        p,
        action,
        &Resource {
            id: row.id,
            module: MODULE,
            visibility,
            acl_principals: &row.acl_principals,
            data_class,
        },
        facts,
    )
}

/// May `p` edit what a meeting shows (title, summary, decisions, items)? Agents never do in M0.
pub(crate) fn require_edit(
    p: &Principal,
    row: &MeetingRow,
    facts: &ProjectFacts,
) -> Result<(), MeetingsError> {
    if is_agent(p) {
        return Err(MeetingsError::Forbidden);
    }
    match decision(p, row, Action::Write, facts) {
        ProjectDecision::Allow => Ok(()),
        ProjectDecision::NotFound => Err(MeetingsError::NotFound),
        ProjectDecision::Conflict => Err(MeetingsError::ProjectArchived),
        ProjectDecision::Forbidden(Reason::Scope | Reason::AgentCeiling | Reason::Role) => {
            Err(MeetingsError::Forbidden)
        }
    }
}

/// The token's write scope for Meetings: a ceiling (ADR-0009) that no role or admin exception
/// lifts. A session (no scopes) passes.
pub(crate) fn require_write_scope(p: &Principal) -> Result<(), MeetingsError> {
    let Some(scopes) = &p.scopes else {
        return Ok(());
    };
    let ok = MODULE
        .parse::<wrapt_authz::ModuleName>()
        .is_ok_and(|m| scopes.grants_module(m, wrapt_authz::ScopeLevel::Write));
    if ok {
        Ok(())
    } else {
        Err(MeetingsError::Forbidden)
    }
}

/// Whether the caller is the meeting owner.
pub(crate) fn is_owner(p: &Principal, row: &MeetingRow) -> bool {
    row.owner_user_id == Some(p.user_id.as_uuid())
}

/// The caller must be the meeting owner (and not an agent).
pub(crate) fn require_owner(
    p: &Principal,
    row: &MeetingRow,
    facts: &ProjectFacts,
) -> Result<(), MeetingsError> {
    require_edit(p, row, facts)?;
    if is_owner(p, row) {
        Ok(())
    } else {
        Err(MeetingsError::Forbidden)
    }
}

/// Checks the version the caller read against the row.
pub(crate) fn check_version(
    row: &MeetingRow,
    expected: Option<wrapt_core::Version>,
) -> Result<(), MeetingsError> {
    let current =
        wrapt_core::Version::try_from(row.version).map_err(|_| MeetingsError::Unavailable)?;
    match expected {
        Some(v) if v != current => Err(MeetingsError::VersionConflict { current }),
        _ => Ok(()),
    }
}

/// A person as the screens show them, looked up once per user for a request.
pub(crate) struct People<'a> {
    identity: &'a Identity,
    cache: HashMap<Uuid, Option<(String, Option<String>)>>,
}

impl<'a> People<'a> {
    pub(crate) fn new(identity: &'a Identity) -> Self {
        Self {
            identity,
            cache: HashMap::new(),
        }
    }

    /// The name and avatar of a user; `None` for a user that is gone.
    pub(crate) async fn user(&mut self, id: Uuid) -> Option<(String, Option<String>)> {
        if let Some(found) = self.cache.get(&id) {
            return found.clone();
        }
        let found = match self
            .identity
            .user(wrapt_core::id::UserId::from_uuid(id))
            .await
        {
            Ok(user) => user.map(|u| (u.display_name, u.avatar_url)),
            Err(e) => {
                tracing::warn!(error = %e, "a user lookup failed");
                None
            }
        };
        self.cache.insert(id, found.clone());
        found
    }

    /// Names `ids` with one directory lookup (`Identity::display_names`, PF-13), so the
    /// per-user lookups of [`user`](Self::user) that follow hit the cache. An id the directory
    /// does not return (gone or not visible to the viewer) is left to the single lookup, which
    /// answers it exactly as before.
    pub(crate) async fn preload(&mut self, cx: &wrapt_core::Ctx, ids: Vec<Uuid>) {
        let mut wanted: Vec<wrapt_core::id::UserId> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if !self.cache.contains_key(&id) && seen.insert(id) {
                wanted.push(wrapt_core::id::UserId::from_uuid(id));
            }
        }
        if wanted.is_empty() {
            return;
        }
        match self.identity.display_names(cx, &wanted).await {
            Ok(found) => {
                for (id, entry) in found {
                    self.cache
                        .insert(id.as_uuid(), Some((entry.display_name, entry.avatar_url)));
                }
            }
            Err(e) => tracing::warn!(error = %e, "a directory lookup failed"),
        }
    }

    /// A person with an account (by user id), else by the name and address on the row.
    pub(crate) async fn person(
        &mut self,
        user: Option<Uuid>,
        name: &str,
        email: Option<&str>,
        internal: bool,
    ) -> PersonSummary {
        let account = match user {
            Some(id) => self.user(id).await,
            None => None,
        };
        let (shown, avatar) = account.unwrap_or_else(|| (String::new(), None));
        let name = if shown.is_empty() {
            display(name, email)
        } else {
            shown
        };
        PersonSummary {
            name,
            user_id: user.map(wrapt_core::id::UserId::from_uuid),
            avatar_url: avatar,
            external: !internal,
        }
    }
}

/// The name shown for a participant row: the name, else the local part of the address.
pub(crate) fn display(name: &str, email: Option<&str>) -> String {
    let name = name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    email
        .and_then(|e| e.split('@').next())
        .filter(|l| !l.is_empty())
        .map_or_else(|| "Participant".to_owned(), str::to_owned)
}

/// A timestamp as microseconds, the resolution of the database.
pub(crate) fn micros(t: Timestamp) -> i64 {
    t.as_jiff().as_microsecond()
}

/// The timestamp of `micros` microseconds since the epoch.
pub(crate) fn from_micros(us: i64) -> Option<Timestamp> {
    jiff::Timestamp::from_microsecond(us)
        .ok()
        .map(Timestamp::from_jiff)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_canonical_meeting_keys_parse() {
        assert_eq!(number_of("M-41"), Some(41));
        for bad in [
            "M-0", "M-01", "M-", "m-1", "T-1", "M-1x", "M--1", "", "M-1 ",
        ] {
            assert_eq!(number_of(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_participant_without_a_name_shows_the_start_of_the_address() {
        assert_eq!(
            display("  Ada Example ", Some("ada@x.example")),
            "Ada Example"
        );
        assert_eq!(display("", Some("ada@x.example")), "ada");
        assert_eq!(display("", None), "Participant");
    }
}
