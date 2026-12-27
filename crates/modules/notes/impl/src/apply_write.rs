//! Creation and attachment proposals: ledger first, reviewer rights, proposer attribution.
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery};
use wrapt_notes_api::{AgentPolicy, AttachNote, CreateNote, NotesError};
use wrapt_shell_api::*;

use crate::{
    LateEditHandler, ledger,
    page_sql::{self, Life, Which},
    pages::{effective_policy, read_role, require_row, write_role},
    service::{Failure, Service, is_agent},
};

/// Registers Notes' creation and attachment kinds over the existing late Notes handles.
#[must_use]
pub fn write_handlers(late: LateEditHandler) -> Vec<Arc<dyn ApplyHandler>> {
    vec![
        Arc::new(Handler {
            late: late.clone(),
            create: true,
        }),
        Arc::new(Handler {
            late,
            create: false,
        }),
    ]
}
struct Handler {
    late: LateEditHandler,
    create: bool,
}
fn unknown<T>(_: T) -> ApplyError {
    ApplyError::Unknown("the Notes operation could not be confirmed".into())
}
fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}
fn failure(e: Failure) -> ApplyError {
    match e {
        Failure::Error(e) => refused(e.error_code(), &e.to_string()),
        _ => unknown(()),
    }
}
fn generation(a: Attempt) -> i64 {
    i64::try_from(a.0).unwrap_or(i64::MAX)
}

/// Reads the committed document sequence under the collaboration writer's barrier. Projection
/// may lag, and compaction may have moved the newest update into the snapshot.
async fn document_sequence(tx: &mut Tx, note: Uuid) -> Result<i64, ApplyError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
        .bind(note.to_string())
        .execute(&mut **tx)
        .await
        .map_err(unknown)?;
    sqlx::query_scalar(
        "SELECT GREATEST(
            (SELECT max(seq) FROM notes.doc_update WHERE note_id = $1),
            (SELECT upto_seq FROM notes.doc_snapshot WHERE note_id = $1), 0)",
    )
    .bind(note)
    .fetch_one(&mut **tx)
    .await
    .map_err(unknown)
}
fn floor(policy: AgentPolicy, view: &ProposalView) -> Option<PolicyFloor> {
    if view.proposer.kind() != wrapt_core::actor::ActorKind::Agent {
        return None;
    }
    match policy {
        AgentPolicy::Direct => None,
        AgentPolicy::Review => Some(PolicyFloor::Review),
        AgentPolicy::ReadOnly => Some(PolicyFloor::Deny),
    }
}
fn no_edits(edits: Option<&Value>) -> Result<(), ApplyError> {
    if edits.is_some() {
        Err(refused(
            ErrorCode::ValidationFailed,
            "approve the Notes change as proposed, or propose it again",
        ))
    } else {
        Ok(())
    }
}
fn target(v: &ProposalView) -> Result<&Target, ApplyError> {
    v.target.as_ref().ok_or_else(|| {
        refused(
            ErrorCode::ValidationFailed,
            "an attachment proposal needs a page",
        )
    })
}
fn attachment(v: &ProposalView) -> Result<(bool, AttachNote), ApplyError> {
    let attach = match v.payload["op"].as_str() {
        Some("attach") => true,
        Some("detach") => false,
        _ => {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "op must be attach or detach",
            ));
        }
    };
    let reference = v.payload["target"]
        .as_str()
        .ok_or_else(|| refused(ErrorCode::ValidationFailed, "an attachment needs a target"))?;
    Ok((
        attach,
        AttachNote {
            target: reference.into(),
        },
    ))
}

impl Service {
    /// Normalizes a parent-only tool request and keeps the review payload's explicit space.
    pub(crate) async fn create_input(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        args: &Value,
    ) -> Result<CreateNote, Failure> {
        let mut body = args
            .as_object()
            .cloned()
            .ok_or_else(|| NotesError::Invalid(vec![]))?;
        body.remove("reason");
        body.remove("confidence");
        if body.get("space_id").is_none_or(Value::is_null) {
            let parent = body
                .get("parent")
                .and_then(Value::as_str)
                .ok_or(NotesError::NotFound)?;
            let which = page_sql::parse_key(parent).ok_or(NotesError::NotFound)?;
            let loaded = page_sql::load(tx, cx.principal(), which, Life::Live, false)
                .await?
                .ok_or(NotesError::NotFound)?;
            read_role(cx.principal(), &loaded)?;
            body.insert("space_id".into(), json!(loaded.row.space_id));
        }
        serde_json::from_value(Value::Object(body)).map_err(|_| {
            NotesError::Invalid(vec![wrapt_core::FieldError::new(
                "/",
                "invalid",
                "Invalid page creation.",
            )])
            .into()
        })
    }

    /// The precise user attachment identity, through the graph's authorized read contract.
    pub(crate) async fn attachment_id(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        note: Uuid,
        to: Uuid,
    ) -> Result<Option<Uuid>, Failure> {
        let mut query = LinksQuery {
            direction: LinkDirection::Out,
            kind: Some("attached".into()),
            limit: LinksQuery::MAX_LIMIT,
            ..Default::default()
        };
        loop {
            let page = self
                .deps
                .graph
                .links(tx, cx.principal(), note, &query)
                .await?;
            if let Some(link) = page
                .items
                .iter()
                .find(|l| l.other.id == to && l.source == "user" && l.anchor.is_none())
            {
                return Ok(Some(link.link_id));
            }
            match page.next {
                Some(next) => query.after = Some(next),
                None => return Ok(None),
            }
        }
    }
}
impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .deps()
            .cloned()
            .map(Service::new)
            .ok_or_else(|| unknown(()))
    }
    async fn inspect_attach(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        v: &ProposalView,
        write: bool,
    ) -> Result<
        (
            crate::page_sql::Loaded,
            AttachNote,
            Uuid,
            Vec<wrapt_core::principal::DataClass>,
        ),
        ApplyError,
    > {
        let t = target(v)?;
        let (_, input) = attachment(v)?;
        let loaded = page_sql::load(tx, cx.principal(), Which::Id(t.id), Life::Live, write)
            .await
            .map_err(failure)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "the page cannot be read"))?;
        if write {
            s.project_writable(cx, loaded.row.project_id)
                .await
                .map_err(|e| failure(e.into()))?;
            write_role(cx.principal(), &loaded)
        } else {
            read_role(cx.principal(), &loaded)
        }
        .map_err(|e| failure(e.into()))?;
        let (id, _) = s
            .resolve_target(tx, cx.principal(), &input.target, "/target")
            .await
            .map_err(failure)?;
        if id == loaded.row.id {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "a page cannot attach to itself",
            ));
        }
        let mut classes = loaded
            .row
            .data_class
            .as_deref()
            .and_then(|c| c.parse().ok())
            .into_iter()
            .collect::<Vec<_>>();
        let acl = s
            .deps
            .graph
            .entity_acl(tx, cx.principal(), &[id])
            .await
            .map_err(|_| unknown(()))?;
        if let Some(class) = acl.get(&id).and_then(|a| a.acl.data_class)
            && !classes.contains(&class)
        {
            classes.push(class);
        }
        Ok((loaded, input, id, classes))
    }
    async fn create_apply(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        v: &ProposalView,
    ) -> Result<Applied, ApplyError> {
        let input = s.create_input(tx, cx, &v.payload).await.map_err(failure)?;
        let (policy, _) = s
            .creation_destination(tx, cx, &input)
            .await
            .map_err(failure)?;
        if is_agent(cx) && policy != AgentPolicy::Direct {
            return Err(refused(
                ErrorCode::Forbidden,
                "the destination holds agent writes",
            ));
        }
        let done = s
            .create_approved_in(tx, cx, &input, v.proposer.clone())
            .await
            .map_err(failure)?;
        let doc_version = document_sequence(tx, done.note.id.as_uuid()).await?;
        Ok(Applied {
            version: Some(done.note.version),
            created_ref: Some(done.note.key.parse().map_err(unknown)?),
            created_id: Some(done.note.id.as_uuid()),
            at: cx.now(),
            inverse: json!({"doc_version":doc_version}),
        })
    }
    async fn attach_apply(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        v: &ProposalView,
    ) -> Result<Applied, ApplyError> {
        let (loaded, input, id, _) = self.inspect_attach(s, tx, cx, v, true).await?;
        if is_agent(cx) && effective_policy(&loaded).map_err(unknown)? != AgentPolicy::Direct {
            return Err(refused(ErrorCode::Forbidden, "the page holds agent writes"));
        }
        let (attach, _) = attachment(v)?;
        let before = s
            .attachment_id(tx, cx, loaded.row.id, id)
            .await
            .map_err(failure)?;
        let before_refs = s
            .attached_of(tx, cx.principal(), loaded.row.id)
            .await
            .map_err(failure)?
            .into_iter()
            .map(|(r, _)| r.reference)
            .collect::<Vec<_>>();
        let done = s
            .approved(v.proposer.clone())
            .attach_in(tx, cx, Which::Id(loaded.row.id), &input, attach, None)
            .await
            .map_err(failure)?;
        let after = s
            .attachment_id(tx, cx, loaded.row.id, id)
            .await
            .map_err(failure)?;
        Ok(Applied {
            version: Some(done.note.version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse: json!({"op":if attach{"attach"}else{"detach"},"noop":before==after,"ref":input.target,"link_id":if attach{after}else{before},"before_refs":before_refs,"after_refs":done.note.attached.iter().map(|r|&r.reference).collect::<Vec<_>>()}),
        })
    }
}
#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        if self.create {
            "notes.create"
        } else {
            "notes.attach"
        }
    }
    fn class(&self) -> ProposalClass {
        if self.create {
            ProposalClass::EntityCreate
        } else {
            ProposalClass::EntityPatch
        }
    }
    /// A note lands in its space's project (ADR-0112, Projects FU2); an attachment has a target.
    async fn destination_project(
        &self,
        cx: &Ctx,
        v: &ProposalView,
    ) -> Result<Option<Uuid>, ApplyError> {
        if !self.create {
            return Ok(None);
        }
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
        let input = s
            .create_input(&mut tx, cx, &v.payload)
            .await
            .map_err(failure)?;
        let space = crate::repo::read_space(
            &mut tx,
            cx.principal().user_id.as_uuid(),
            input.space_id.as_uuid(),
            false,
        )
        .await
        .map_err(|e| failure(e.into()))?;
        let _ = tx.rollback().await;
        let space = space.ok_or_else(|| failure(NotesError::NotFound.into()))?;
        let project = space
            .space
            .project_id
            .unwrap_or(crate::project_scope::DEFAULT_PROJECT_ID);
        // The same rules as a direct create: reach, the module switch, an archived project.
        let principal = cx.principal();
        if !principal.projects.contains(project) {
            return Err(failure(NotesError::NotFound.into()));
        }
        if principal
            .modules_off
            .iter()
            .any(|off| off.project == project && off.module == "notes")
        {
            return Err(failure(NotesError::ProjectModuleDisabled.into()));
        }
        s.project_writable(cx, Some(project))
            .await
            .map_err(|e| failure(e.into()))?;
        Ok(Some(project))
    }
    async fn validate(
        &self,
        cx: &Ctx,
        v: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        no_edits(edits)?;
        let s = self.service()?;
        s.enabled(cx).map_err(|e| failure(e.into()))?;
        let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
        if self.create {
            // The shell binds a completed creation to its recorded result before rendering it.
            if let Some(target) = &v.target
                && !v.applied.as_ref().is_some_and(|applied| {
                    applied.created_id == Some(target.id)
                        && applied.created_ref.as_ref() == Some(&target.reference)
                })
            {
                return Err(refused(
                    ErrorCode::ValidationFailed,
                    "a creation has no target",
                ));
            }
            let input = s
                .create_input(&mut tx, cx, &v.payload)
                .await
                .map_err(failure)?;
            let (policy, acl) = s
                .creation_destination(&mut tx, cx, &input)
                .await
                .map_err(failure)?;
            let mut classes = acl.data_class.into_iter().collect::<Vec<_>>();
            let mut ids = Vec::new();
            for reference in &input.attach_to {
                let (id, _) = s
                    .resolve_target(&mut tx, cx.principal(), reference, "/attach_to")
                    .await
                    .map_err(failure)?;
                ids.push(id);
            }
            let targets = s
                .deps
                .graph
                .entity_acl(&mut tx, cx.principal(), &ids)
                .await
                .map_err(|_| unknown(()))?;
            for target in targets.values() {
                if let Some(class) = target.acl.data_class
                    && !classes.contains(&class)
                {
                    classes.push(class);
                }
            }
            Ok(Validated {
                version: None,
                fields: vec!["title".into(), "body".into(), "attached_to".into()],
                field_classes: classes,
                current: Map::new(),
                policy_floor: floor(policy, v),
                acl: Some(acl),
            })
        } else {
            let (loaded, _, _, classes) = self.inspect_attach(&s, &mut tx, cx, v, true).await?;
            let refs = s
                .attached_of(&mut tx, cx.principal(), loaded.row.id)
                .await
                .map_err(failure)?;
            Ok(Validated {
                version: Some(loaded.row.version),
                fields: vec!["attached_to".into()],
                field_classes: classes,
                current: Map::from_iter([(
                    "attached_to".into(),
                    json!(refs.iter().map(|(r, _)| &r.reference).collect::<Vec<_>>()),
                )]),
                policy_floor: floor(effective_policy(&loaded).map_err(unknown)?, v),
                acl: None,
            })
        }
    }
    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
        let row = ledger::lock(&mut tx, call.view.id.as_uuid(), ledger::APPLY)
            .await
            .map_err(unknown)?;
        if let Some(result) = row.result {
            return serde_json::from_value(result).map_err(unknown);
        }
        if generation(call.attempt) <= row.fenced_through {
            return Err(ApplyError::Fenced);
        }
        no_edits(call.edits)?;
        s.enabled(cx).map_err(|e| failure(e.into()))?;
        let result = if self.create {
            self.create_apply(&s, &mut tx, cx, call.view).await?
        } else {
            self.attach_apply(&s, &mut tx, cx, call.view).await?
        };
        ledger::record(
            &mut tx,
            call.view.id.as_uuid(),
            ledger::APPLY,
            &serde_json::to_value(&result).map_err(unknown)?,
        )
        .await
        .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(result)
    }
    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
        let row = ledger::lock(&mut tx, call.view.id.as_uuid(), ledger::REVERT)
            .await
            .map_err(unknown)?;
        if let Some(result) = row.result {
            return serde_json::from_value(result).map_err(unknown);
        }
        if generation(call.attempt) <= row.fenced_through {
            return Err(ApplyError::Fenced);
        }
        s.enabled(cx).map_err(|e| failure(e.into()))?;
        let version = if self.create {
            let id = call.applied.created_id.ok_or_else(|| unknown(()))?;
            // Lock before the page row, as the collaboration writer does, and hold through trash.
            let doc_version = document_sequence(&mut tx, id).await?;
            let loaded = page_sql::load(&mut tx, cx.principal(), Which::Id(id), Life::Live, true)
                .await
                .map_err(failure)?
                .ok_or_else(|| refused(ErrorCode::NotFound, "the page cannot be read"))?;
            write_role(cx.principal(), &loaded).map_err(|e| failure(e.into()))?;
            s.project_writable(cx, loaded.row.project_id)
                .await
                .map_err(|e| failure(e.into()))?;
            require_row(cx.principal(), Action::Delete, &loaded.row)
                .map_err(|e| failure(e.into()))?;
            let children: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM notes.note WHERE parent_id=$1 AND deleted_at IS NULL)",
            )
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unknown)?;
            if Some(loaded.row.version) != call.applied.version
                || json!(doc_version) != call.applied.inverse["doc_version"]
                || children
            {
                return Err(ApplyError::Conflict {
                    current: json!({"version":loaded.row.version}),
                });
            }
            s.trash_in(&mut tx, cx, Which::Id(id), None)
                .await
                .map_err(failure)?;
            loaded.row.version.next()
        } else {
            // Authorization also covers a no-op; only a recorded result bypasses it.
            let (loaded, _, _, _) = self
                .inspect_attach(&s, &mut tx, cx, call.view, true)
                .await?;
            if call.applied.inverse["noop"] == true {
                Some(loaded.row.version)
            } else {
                let reference = call.applied.inverse["ref"]
                    .as_str()
                    .ok_or_else(|| unknown(()))?;
                let (id, _) = s
                    .resolve_target(&mut tx, cx.principal(), reference, "/target")
                    .await
                    .map_err(failure)?;
                let now = s
                    .attachment_id(&mut tx, cx, loaded.row.id, id)
                    .await
                    .map_err(failure)?;
                let attach = call.applied.inverse["op"] == "attach";
                let recorded = call.applied.inverse["link_id"]
                    .as_str()
                    .and_then(|s| s.parse::<Uuid>().ok());
                if (attach && (recorded.is_none() || now != recorded)) || (!attach && now.is_some())
                {
                    return Err(ApplyError::Conflict { current: json!({}) });
                }
                let done = s
                    .attach_in(
                        &mut tx,
                        cx,
                        Which::Id(loaded.row.id),
                        &AttachNote {
                            target: reference.into(),
                        },
                        !attach,
                        None,
                    )
                    .await
                    .map_err(failure)?;
                Some(done.note.version)
            }
        };
        let result = Reverted {
            version,
            at: cx.now(),
        };
        ledger::record(
            &mut tx,
            call.view.id.as_uuid(),
            ledger::REVERT,
            &serde_json::to_value(&result).map_err(unknown)?,
        )
        .await
        .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(result)
    }
    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let s = self.service().map_err(|e| SettleError(e.to_string()))?;
        let cx = Ctx::system("notes.apply", s.deps.clock.clone());
        let mut tx = s.begin(&cx).await.map_err(|e| SettleError(e.to_string()))?;
        let operation = match op {
            Operation::Apply => ledger::APPLY,
            Operation::Revert => ledger::REVERT,
        };
        let row = ledger::lock(&mut tx, id.as_uuid(), operation)
            .await
            .map_err(|e| SettleError(e.to_string()))?;
        if let Some(result) = row.result {
            return match op {
                Operation::Apply => serde_json::from_value(result).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(result).map(Settled::Reverted),
            }
            .map_err(|e| SettleError(e.to_string()));
        }
        ledger::fence(&mut tx, id.as_uuid(), operation, generation(through))
            .await
            .map_err(|e| SettleError(e.to_string()))?;
        tx.commit().await.map_err(|e| SettleError(e.to_string()))?;
        Ok(Settled::NotApplied)
    }
    async fn render_diff(&self, cx: &Ctx, v: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| failure(e.into()))?;
        if self.create {
            let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
            let input = s
                .create_input(&mut tx, cx, &v.payload)
                .await
                .map_err(failure)?;
            s.read_creation_destination(&mut tx, cx, &input)
                .await
                .map_err(failure)?;
            let fields = [
                ("title", "Title", "text"),
                ("markdown", "Body", "markdown"),
                ("attach_to", "Attached to", "refs"),
            ]
            .into_iter()
            .filter_map(|(key, label, value_type)| {
                v.payload.get(key).map(|value| DiffField {
                    label: label.into(),
                    value: value.clone(),
                    value_type: value_type.into(),
                })
            })
            .collect();
            Ok(DiffDoc::EntityCreate {
                entity_kind: "note".into(),
                fields,
            })
        } else {
            let mut tx = s.begin(cx).await.map_err(|e| failure(e.into()))?;
            let (loaded, input, _, _) = self.inspect_attach(&s, &mut tx, cx, v, false).await?;
            let current = json!(
                s.attached_of(&mut tx, cx.principal(), loaded.row.id)
                    .await
                    .map_err(failure)?
                    .iter()
                    .map(|(r, _)| &r.reference)
                    .collect::<Vec<_>>()
            );
            let before = v
                .applied
                .as_ref()
                .map(|a| &a.inverse["before_refs"])
                .or_else(|| v.validated.as_ref().and_then(|v| v.get("attached_to")))
                .unwrap_or(&current);
            let mut visible = Vec::new();
            for reference in before
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if s.resolve_target(&mut tx, cx.principal(), reference, "/target")
                    .await
                    .is_ok()
                {
                    visible.push(reference.to_owned());
                }
            }
            let before = json!(visible);
            let (attach, _) = attachment(v)?;
            if attach && !visible.contains(&input.target) {
                visible.push(input.target);
            } else if !attach {
                visible.retain(|r| r != &input.target);
            }
            Ok(DiffDoc::EntityPatch {
                rows: vec![DiffRow {
                    field: "attached_to".into(),
                    label: "Attached to".into(),
                    value_type: DiffValueType::Refs,
                    before,
                    after: json!(visible),
                    source: None,
                    confidence: None,
                    edited: None,
                    proposed: None,
                }],
            })
        }
    }
}
