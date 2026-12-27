//! Who may open and edit a board's document (ADR-0101 section 3): the effective role from the
//! `boards.board` columns and `boards.board_member` through the same logic the service uses
//! (`roles`, ADR-0009 `decide`), as a batch for the 10 s re-evaluation and inside the leader's
//! fenced transaction for server operations.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, decide};
use wrapt_boards_api::{AgentPolicy, BoardRole, MODULE};
use wrapt_collab::{
    AccessEvent, AuthzError, ClosedReason, CollabAuthority, CollabError, DocAccess, DocId, Need,
    Verdict,
};
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_settings::Settings;

use crate::repo::{self, BoardRow, COLS, Which};
use crate::roles::{Access, Need as RoleNeed, allows, effective_role};
use crate::{ENABLED, SCHEMA};

/// The `NOTIFY` channel of access changes (`repo::notify_access`, written in the same
/// transaction as `boards.board.shared`).
pub(crate) const ACCESS_CHANNEL: &str = "boards_access";

/// What a principal may do to one board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Judgement {
    /// The principal cannot see the board.
    Hidden,
    /// The board is in the trash.
    Trashed,
    /// The board is open to the principal with this role.
    Open {
        /// The effective role.
        role: BoardRole,
        /// Whether Update frames are accepted.
        may_write: bool,
    },
}

/// Decides what `principal` may do to `row`, given the member rows that name them.
pub(crate) fn judge(
    principal: &Principal,
    row: &BoardRow,
    members: &[(Uuid, BoardRole)],
) -> Judgement {
    judge_for(principal, row, members, false)
}

/// [`judge`] for an agent's undo of its own batch (`undo`): a board that holds agents' changes
/// for review still lets the agent take its own change back (ADR-0103); a read-only board, the
/// role, the archive and the trash decide as for any write.
pub(crate) fn judge_for(
    principal: &Principal,
    row: &BoardRow,
    members: &[(Uuid, BoardRole)],
    undo: bool,
) -> Judgement {
    let data_class = row
        .data_class
        .as_deref()
        .and_then(|c| c.parse::<DataClass>().ok());
    let resource = Resource {
        id: row.id,
        module: MODULE,
        visibility: row.authz_visibility(),
        acl_principals: &row.acl_principals,
        data_class,
    };
    // A board of a project the principal does not reach, or where Boards is off, is hidden.
    if !crate::scope::reaches(principal, row.project_id) {
        return Judgement::Hidden;
    }
    if decide(principal, Action::Read, &resource) != Decision::Allow {
        return Judgement::Hidden;
    }
    // A class this process does not know hides the board from everyone but the system.
    if row.data_class.is_some() && data_class.is_none() && !principal.is_system() {
        return Judgement::Hidden;
    }
    let Some(role) = effective_role(
        principal,
        &Access {
            owner: row.owner_id,
            visibility: row.authz_visibility(),
            org_role: row.org_role,
            members,
        },
    ) else {
        return Judgement::Hidden;
    };
    if row.deleted_at.is_some() {
        return Judgement::Trashed;
    }
    let agent_ok = (principal.kind != PrincipalKind::Agent && principal.plugin_id.is_none())
        || row.agent_policy == AgentPolicy::Direct
        || (undo && row.agent_policy == AgentPolicy::Review);
    // A company template is edited by its owner and admins only (BRD-FR-62).
    let may_write = allows(Some(role), RoleNeed::Write)
        && (!row.is_template || role == BoardRole::Owner)
        && row.archived_at.is_none()
        && agent_ok
        && decide(principal, Action::Write, &resource) == Decision::Allow;
    Judgement::Open { role, may_write }
}

/// Checks `need` for `caller` on `doc` and locks the board row, inside `tx` (the leader's fenced
/// transaction). The row lock makes a role change wait for this write, or this write see the
/// change. Handlers that must look at a ledger before they authorize call it themselves.
pub(crate) async fn authorize_tx(
    tx: &mut Tx,
    caller: &Principal,
    doc: DocId,
    need: Need,
) -> Result<(), AuthzError> {
    authorize_tx_for(tx, caller, doc, need, false).await
}

/// [`authorize_tx`] for an agent's undo of its own batch (see [`judge_for`]).
pub(crate) async fn authorize_undo_tx(
    tx: &mut Tx,
    caller: &Principal,
    doc: DocId,
) -> Result<(), AuthzError> {
    authorize_tx_for(tx, caller, doc, Need::Write, true).await
}

async fn authorize_tx_for(
    tx: &mut Tx,
    caller: &Principal,
    doc: DocId,
    need: Need,
    undo: bool,
) -> Result<(), AuthzError> {
    let row = repo::find(tx, Which::Id(doc), true)
        .await
        .map_err(|_| AuthzError::Unavailable)?
        .ok_or(AuthzError::NotFound)?;
    let members = repo::rows_for(tx, &[doc], &caller.principal_ids)
        .await
        .map_err(|_| AuthzError::Unavailable)?;
    let rows: Vec<(Uuid, BoardRole)> = members.iter().map(|(_, p, r)| (*p, *r)).collect();
    match judge_for(caller, &row, &rows, undo) {
        Judgement::Hidden | Judgement::Trashed => Err(AuthzError::NotFound),
        Judgement::Open { may_write, .. } => {
            if need == Need::Write && !may_write {
                Err(AuthzError::Forbidden)
            } else {
                Ok(())
            }
        }
    }
}

/// The access rules of Boards for the collaboration runtime.
pub struct BoardsAuthority {
    db: Db,
    clock: Arc<dyn Clock>,
    settings: Settings,
    /// The project registry: a board of an archived project stays readable and takes no writes
    /// (ADR-0112). Absent, no project is read as archived.
    directory: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// Whether the plugin is available (the plugin gate says `enabled`). Absent, always.
    available: Option<Availability>,
}

/// The probe of the plugin's state: `false` while Boards is disabled, in maintenance or purged.
pub type Availability = Arc<dyn Fn() -> bool + Send + Sync>;

impl BoardsAuthority {
    /// An authority over the application pool, the clock and the runtime settings
    /// (`boards.enabled`).
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, settings: Settings) -> Self {
        Self {
            db,
            clock,
            settings,
            directory: None,
            available: None,
        }
    }

    /// The same authority gated by the plugin's state: while `available` answers `false` every
    /// document is hidden (open sessions end at the next re-evaluation) and the authority is not
    /// enabled (PL7, ADR-0115).
    #[must_use]
    pub fn with_availability(mut self, available: Availability) -> Self {
        self.available = Some(available);
        self
    }

    fn is_available(&self) -> bool {
        self.available.as_ref().is_none_or(|probe| probe())
    }

    /// The same authority, refusing writes to the boards of archived projects.
    #[must_use]
    pub fn with_directory(
        mut self,
        directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    ) -> Self {
        self.directory = Some(directory);
        self
    }

    async fn archived(&self, projects: &[Option<Uuid>]) -> Result<Vec<Uuid>, CollabError> {
        match &self.directory {
            None => Ok(Vec::new()),
            Some(d) => crate::scope::archived_among(d.as_ref(), projects)
                .await
                .map_err(|e| {
                    tracing::warn!(error = %e, "the projects registry failed in an access check");
                    CollabError::Hook("the access check could not run".to_owned())
                }),
        }
    }
}

fn db_error(error: &sqlx::Error) -> CollabError {
    tracing::warn!(%error, "a boards access check failed");
    CollabError::Hook("the access check could not run".to_owned())
}

#[async_trait]
impl CollabAuthority for BoardsAuthority {
    fn enabled(&self, principal: &Principal) -> bool {
        self.is_available() && self.settings.is_on(&ENABLED, principal)
    }

    async fn verdicts(
        &self,
        principal: &Principal,
        docs: &[DocId],
    ) -> Result<HashMap<DocId, Verdict>, CollabError> {
        // The plugin is not enabled: no board exists for anybody, so sessions close.
        if !self.is_available() {
            return Ok(docs
                .iter()
                .map(|doc| (*doc, Verdict::Closed(ClosedReason::Removed)))
                .collect());
        }
        // As the module role, in a short transaction that only reads.
        let cx = Ctx::system("boards.collab", Arc::clone(&self.clock));
        let mut conn = Tx::begin(&self.db, SCHEMA, &cx).await.map_err(|e| {
            tracing::warn!(error = %e, "a boards access check could not start");
            CollabError::Hook("the access check could not run".to_owned())
        })?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLS} FROM boards.board b WHERE b.id = ANY($1)"
        )))
        .bind(docs)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| db_error(&e))?;
        let members = sqlx::query(
            "SELECT board_id, principal, role FROM boards.board_member
             WHERE board_id = ANY($1) AND principal = ANY($2)",
        )
        .bind(docs)
        .bind(&principal.principal_ids)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| db_error(&e))?;
        conn.rollback().await.map_err(|e| {
            tracing::warn!(error = %e, "a boards access check could not end");
            CollabError::Hook("the access check could not run".to_owned())
        })?;
        let mut by_board: HashMap<Uuid, Vec<(Uuid, BoardRole)>> = HashMap::new();
        for row in &members {
            let role: String = row.try_get("role").map_err(|e| db_error(&e))?;
            if let Some(role) = BoardRole::parse(&role) {
                by_board
                    .entry(row.try_get("board_id").map_err(|e| db_error(&e))?)
                    .or_default()
                    .push((row.try_get("principal").map_err(|e| db_error(&e))?, role));
            }
        }
        let mut boards = Vec::with_capacity(rows.len());
        for row in &rows {
            boards.push(
                repo::board_row(row)
                    .map_err(|_| CollabError::Hook("a board row is unreadable".to_owned()))?,
            );
        }
        let projects: Vec<Option<Uuid>> = boards.iter().map(|b| b.project_id).collect();
        let archived = self.archived(&projects).await?;
        let mut out = HashMap::new();
        for board in boards {
            let rows = by_board.get(&board.id).map_or(&[][..], Vec::as_slice);
            let verdict = match judge(principal, &board, rows) {
                Judgement::Hidden => Verdict::Closed(ClosedReason::Removed),
                Judgement::Trashed => Verdict::Closed(ClosedReason::Trashed),
                Judgement::Open { role, may_write } => Verdict::Open(DocAccess {
                    role: role.as_str().to_owned(),
                    may_write: may_write
                        && !archived.contains(&crate::scope::effective(board.project_id)),
                    scope: None,
                }),
            };
            out.insert(board.id, verdict);
        }
        Ok(out)
    }

    async fn authorize_in_tx(
        &self,
        tx: &mut Tx,
        caller: &Principal,
        doc: DocId,
        need: Need,
    ) -> Result<(), AuthzError> {
        authorize_tx(tx, caller, doc, need).await?;
        if need == Need::Write && !caller.is_system() && self.directory.is_some() {
            let row = repo::find(tx, Which::Id(doc), false)
                .await
                .map_err(|_| AuthzError::Unavailable)?
                .ok_or(AuthzError::NotFound)?;
            let archived = self
                .archived(&[row.project_id])
                .await
                .map_err(|_| AuthzError::Unavailable)?;
            if !archived.is_empty() {
                return Err(AuthzError::Forbidden);
            }
        }
        Ok(())
    }

    fn access_channel(&self) -> &str {
        ACCESS_CHANNEL
    }

    fn parse_notice(&self, payload: &str) -> AccessEvent {
        Uuid::parse_str(payload.trim()).map_or(AccessEvent::All, AccessEvent::Doc)
    }
}
