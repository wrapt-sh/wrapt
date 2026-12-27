//! The Sent list and one message: keyset paging, the caller's own rows, administrators' `all`
//! (audited). No body text is ever read or returned.

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require, require_admin};
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};
use wrapt_outreach_api::{
    ListMessages, MODULE, OutreachError, OutreachSendList, OutreachSendRequest, SendErrorCode,
    SendStatus, Sender, SourceKind, SourceRef,
};

use super::{Service, unavailable};
use crate::repo::{self, After, Filter, SendRow};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;

/// The DTO of a stored row. A value this build does not know is a failed dependency.
pub(crate) fn dto(row: &SendRow) -> Result<OutreachSendRequest, OutreachError> {
    let source_ref = match (&row.source_kind, &row.source_ref) {
        (Some(kind), Some(reference)) => Some(SourceRef {
            kind: SourceKind::parse(kind).ok_or_else(|| unavailable("source kind"))?,
            reference: reference.clone(),
        }),
        _ => None,
    };
    Ok(OutreachSendRequest {
        id: row.id,
        status: SendStatus::parse(&row.status).ok_or_else(|| unavailable("status"))?,
        to: row.to.clone(),
        cc: row.cc.clone(),
        subject: row.subject.clone(),
        error_code: row
            .error_code
            .as_deref()
            .map(|c| SendErrorCode::parse(c).ok_or_else(|| unavailable("error code")))
            .transpose()?,
        sent_at: row.sent_at,
        created_at: row.created_at,
        source_ref,
        subject_refs: row.subject_refs.clone(),
        sender: Sender {
            name: row.sender_name.clone(),
            address: row.sender_address.clone(),
        },
    })
}

fn encode(row: &SendRow) -> String {
    format!("{}_{}", row.created_at.as_microsecond(), row.id.simple())
}

fn decode(cursor: &str) -> Option<After> {
    let (micros, id) = cursor.split_once('_')?;
    Some(After {
        created_at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
        id: Uuid::parse_str(id).ok()?,
    })
}

fn bad(pointer: &str, message: &str) -> OutreachError {
    OutreachError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

impl Service {
    /// Module-level read access: an agent never reads send rows, a guest is refused, a PAT needs
    /// `outreach:read`.
    fn read_access(&self, cx: &Ctx) -> Result<(), OutreachError> {
        self.gate(cx)?;
        let p = cx.principal();
        if p.agent.is_some() || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent {
            return Err(OutreachError::Forbidden);
        }
        require(
            p,
            Action::Read,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|e| {
            if e == AuthzError::NotFound || matches!(e, AuthzError::Forbidden(_)) {
                OutreachError::Forbidden
            } else {
                unavailable(e)
            }
        })
    }

    pub(crate) async fn list_in(
        &self,
        cx: &Ctx,
        query: ListMessages,
    ) -> Result<OutreachSendList, OutreachError> {
        self.read_access(cx)?;
        let me = cx.principal().user_id.as_uuid();
        if query.all && require_admin(cx.principal()).is_err() {
            return Err(OutreachError::Forbidden);
        }
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(bad("/limit", "The limit is 1 to 200."));
        }
        let after = match query.cursor.as_deref() {
            None => None,
            Some(c) => {
                Some(decode(c).ok_or_else(|| bad("/cursor", "Not a cursor this list gave."))?)
            }
        };
        let kind = query.source_kind.map(SourceKind::as_str);
        let projects = self.scope(cx).await?;
        let mut tx = self.begin_read(cx).await?;
        let mut rows = repo::list(
            &mut tx,
            &Filter {
                sender: (!query.all).then_some(me),
                source_kind: kind,
                source_ref: query.source_ref.as_deref(),
                after,
                limit: i64::from(limit) + 1,
                projects,
            },
        )
        .await
        .map_err(unavailable)?;
        if query.all {
            record(
                &mut tx,
                AuditDraft::new(
                    AuditCategory::SensitiveRead,
                    "outreach.messages.read_all",
                    AuditOutcome::Success,
                )
                .details(json!({"rows": rows.len().min(limit as usize)})),
            )
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = if more { rows.last().map(encode) } else { None };
        let items = rows.iter().map(dto).collect::<Result<_, _>>()?;
        Ok(OutreachSendList { items, next_cursor })
    }

    pub(crate) async fn get_in(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<OutreachSendRequest, OutreachError> {
        self.read_access(cx)?;
        let me = cx.principal().user_id.as_uuid();
        let mut tx = self.begin_read(cx).await?;
        let row = repo::by_id(&mut tx, id)
            .await
            .map_err(unavailable)?
            .ok_or(OutreachError::NotFound)?;
        if !Self::reaches(cx, row.project_id) {
            return Err(OutreachError::NotFound);
        }
        if row.sender_user_id != me {
            if require_admin(cx.principal()).is_err() {
                return Err(OutreachError::NotFound);
            }
            record(
                &mut tx,
                AuditDraft::new(
                    AuditCategory::SensitiveRead,
                    "outreach.message.read_other",
                    AuditOutcome::Success,
                )
                .details(json!({"request": row.id.to_string()})),
            )
            .await
            .map_err(unavailable)?;
        }
        tx.commit().await.map_err(unavailable)?;
        dto(&row)
    }
}
