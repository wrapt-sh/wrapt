//! Tasks' C8 handlers: ledger first, reviewer authorization, proposer attribution, then COMMIT.
mod ledger;
mod link;

use crate::{
    LateTasks, repo,
    service::{
        Failure, Service, require_row,
        tool_write::{DescriptionOp, PatchUndo, ReplaceAll, description_ops},
    },
};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::sync::{Arc, OnceLock};
use wrapt_authz::Action;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_db::Tx;
use wrapt_shell_api::*;
use wrapt_tasks_api::{EditDescription, Task, TaskPatch};

/// The shell's proposal service, filled in every process role before tools run.
#[derive(Clone, Default)]
pub struct LateTaskGate(Arc<OnceLock<Arc<dyn ProposalService>>>);
impl LateTaskGate {
    /// An unfilled gate; writes requiring it fail closed.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
    /// Installs the proposal service once; the first value wins.
    pub fn set(&self, service: Arc<dyn ProposalService>) -> bool {
        self.0.set(service).is_ok()
    }
    pub(crate) fn get(&self) -> Option<&Arc<dyn ProposalService>> {
        self.0.get()
    }
}
impl std::fmt::Debug for LateTaskGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateTaskGate")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

/// Registers all three Tasks proposal kinds over one late dependency cell.
#[must_use]
pub fn apply_handlers(late: LateTasks) -> Vec<Arc<dyn ApplyHandler>> {
    let late = late.into_handler_deps();
    vec![
        Arc::new(Handler {
            late: late.clone(),
            kind: Kind::Update,
        }),
        Arc::new(Handler {
            late: late.clone(),
            kind: Kind::Description,
        }),
        Arc::new(Handler {
            late,
            kind: Kind::Link,
        }),
    ]
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Update,
    Description,
    Link,
}
struct Handler {
    late: Arc<OnceLock<crate::TasksDeps>>,
    kind: Kind,
}

pub(super) fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}
fn unknown<T>(_error: T) -> ApplyError {
    ApplyError::Unknown("the Tasks operation could not be confirmed".into())
}
fn failure(error: Failure) -> ApplyError {
    match error {
        Failure::Stale { current, .. } => ApplyError::Stale {
            current: json!({"version":current.version}),
        },
        Failure::Description { conflict, .. } => ApplyError::Stale {
            current: json!({"version":conflict.current.version,"description_rev":conflict.current.description_rev}),
        },
        Failure::Error(error) => refused(error.error_code(), &error.to_string()),
        Failure::Tool(error) => refused(error.code, &error.message),
        _ => unknown(()),
    }
}
fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}
fn target(view: &ProposalView) -> Result<&Target, ApplyError> {
    view.target
        .as_ref()
        .ok_or_else(|| refused(ErrorCode::ValidationFailed, "a Tasks proposal needs a task"))
}
fn version(view: &ProposalView) -> Result<Version, ApplyError> {
    view.base_version
        .or_else(|| {
            view.payload
                .get("base_version")
                .and_then(Value::as_i64)
                .and_then(|v| Version::try_from(v).ok())
        })
        .ok_or_else(|| refused(ErrorCode::PreconditionRequired, "base_version is required"))
}
fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApplyError> {
    serde_json::from_value(value).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the Tasks proposal payload is invalid",
        )
    })
}

pub(crate) fn patch_values(task: &Task, patch: &Value) -> Map<String, Value> {
    let mut current = serde_json::to_value(task)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    current.insert(
        "labels".into(),
        json!(task.labels.iter().map(|l| &l.name).collect::<Vec<_>>()),
    );
    patch
        .as_object()
        .into_iter()
        .flatten()
        .map(|(field, after)| {
            let before = if field == "custom" {
                let mut values = Map::new();
                for key in after.as_object().into_iter().flatten().map(|(key, _)| key) {
                    values.insert(
                        key.clone(),
                        task.custom.get(key).cloned().unwrap_or(Value::Null),
                    );
                }
                Value::Object(values)
            } else {
                current.get(field).cloned().unwrap_or(Value::Null)
            };
            (field.clone(), before)
        })
        .collect()
}
pub(crate) fn field_type(field: &str) -> DiffValueType {
    match field {
        "type" | "status" | "cancel_reason" | "priority" => DiffValueType::Enum,
        "assignee_id" => DiffValueType::People,
        "labels" => DiffValueType::List,
        "due_date" => DiffValueType::Date,
        "parent" => DiffValueType::Refs,
        _ => DiffValueType::Text,
    }
}

fn patch(view: &ProposalView, edits: Option<&Value>) -> Result<Value, ApplyError> {
    let mut patch = view.payload["patch"]
        .as_object()
        .cloned()
        .ok_or_else(|| refused(ErrorCode::ValidationFailed, "a task patch is required"))?;
    // PJ8d: the old Threads project was removed from tasks. A proposal made before that may still
    // carry a `project_id` row; it is skipped (no error, no write), also in reviewer edits.
    patch.remove("project_id");
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let mut edits = edits
            .as_object()
            .ok_or_else(|| {
                refused(
                    ErrorCode::ValidationFailed,
                    "reviewer edits must be a field patch",
                )
            })?
            .clone();
        edits.remove("project_id");
        if edits.keys().any(|key| !patch.contains_key(key)) {
            return Err(refused(
                ErrorCode::Forbidden,
                "reviewer edits must name proposed task fields",
            ));
        }
        patch.extend(edits);
    }
    if patch.keys().any(|field| {
        ![
            "title",
            "type",
            "status",
            "cancel_reason",
            "priority",
            "assignee_id",
            "labels",
            "due_date",
            "parent",
            "custom",
        ]
        .contains(&field.as_str())
    }) {
        return Err(refused(
            ErrorCode::Forbidden,
            "visibility and lifecycle fields cannot be proposed",
        ));
    }
    let value = Value::Object(patch);
    let _: TaskPatch = parse(value.clone())?;
    Ok(value)
}
#[derive(Default, Deserialize)]
struct Description {
    #[serde(default)]
    ops: Vec<DescriptionOp>,
    replace_all: Option<ReplaceAll>,
}
fn description(view: &ProposalView) -> Result<Description, ApplyError> {
    parse(view.payload.clone())
}

impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .get()
            .cloned()
            .map(Service::new)
            .ok_or_else(|| unknown(()))
    }
    async fn read(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        view: &ProposalView,
        lock: bool,
    ) -> Result<repo::Record, ApplyError> {
        s.enabled(cx).map_err(|e| failure(e.into()))?;
        let row = repo::read(
            tx,
            &s.deps.graph,
            cx.principal(),
            repo::Which::Id(target(view)?.id),
            false,
            lock,
        )
        .await
        .map_err(failure)?;
        require_row(cx, Action::Read, &row.row).map_err(|e| failure(e.into()))?;
        Ok(row)
    }
    async fn preview(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &repo::Record,
        view: &ProposalView,
    ) -> Result<String, ApplyError> {
        let mut edit = description(view)?;
        if edit.replace_all.is_some() && !edit.ops.is_empty() {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "choose ops or replace_all",
            ));
        }
        if let [DescriptionOp::ReplaceAll { markdown, base_rev }] = edit.ops.as_slice() {
            if edit.replace_all.is_some() {
                return Err(refused(
                    ErrorCode::ValidationFailed,
                    "choose ops or replace_all",
                ));
            }
            edit.replace_all = Some(ReplaceAll {
                markdown: markdown.clone(),
                base_rev: *base_rev,
            });
        }
        if let Some(replace) = edit.replace_all {
            if row.row.description_rev == replace.base_rev {
                return Ok(replace.markdown);
            }
            let base:Option<String>=sqlx::query_scalar("SELECT markdown FROM tasks.description_history WHERE task_id=$1 AND rev=$2 AND created_at >= $3 - INTERVAL '90 days'").bind(row.row.id).bind(replace.base_rev).bind(cx.now()).fetch_optional(&mut **tx).await.map_err(unknown)?;
            return base
                .and_then(|base| {
                    diffy::merge(&base, &row.row.description_md, &replace.markdown).ok()
                })
                .ok_or_else(|| ApplyError::Stale {
                    current: json!({"description_rev":row.row.description_rev}),
                });
        }
        let _ = s;
        if edit.ops.is_empty() {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "description operations are required",
            ));
        }
        description_ops(&row.row.description_md, &edit.ops).map_err(|_| ApplyError::Stale {
            current: json!({"description_rev":row.row.description_rev}),
        })
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Update => "tasks.update",
            Kind::Description => "tasks.edit_description",
            Kind::Link => "tasks.link",
        }
    }
    fn class(&self) -> ProposalClass {
        if self.kind == Kind::Description {
            ProposalClass::LongText
        } else {
            ProposalClass::EntityPatch
        }
    }
    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(failure)?;
        let row = self.read(&s, &mut tx, cx, view, false).await?;
        require_row(cx, Action::Write, &row.row).map_err(|e| failure(e.into()))?;
        let mut current = Map::new();
        let mut link_classes = Vec::new();
        match self.kind {
            Kind::Update => {
                current = patch_values(
                    &row.task().map_err(|e| failure(e.into()))?,
                    &patch(view, edits)?,
                );
            }
            Kind::Description => {
                if edits.is_some() {
                    return Err(refused(
                        ErrorCode::ValidationFailed,
                        "description operations must be approved as proposed",
                    ));
                }
                self.preview(&s, &mut tx, cx, &row, view).await?;
                current.insert("description".into(), json!(row.row.description_md));
            }
            Kind::Link => {
                link_classes = self.validate_link(&s, &mut tx, cx, view).await?;
                if self.pr_payload(view, edits)?.is_some() {
                    // The changed field is `code_links` (as in the diff), so a guard such as
                    // `only_empty_fields` sees the task's live code links.
                    current.insert(
                        "code_links".into(),
                        self.current_code_links(&mut tx, row.row.id).await?,
                    );
                } else {
                    current.insert(
                        "links".into(),
                        self.current_links(&s, &mut tx, cx, row.row.id).await?,
                    );
                }
            }
        }
        let mut classes: Vec<_> = row
            .row
            .data_class
            .as_deref()
            .and_then(|class| class.parse().ok())
            .into_iter()
            .collect();
        for class in link_classes {
            if !classes.contains(&class) {
                classes.push(class);
            }
        }
        if self.kind != Kind::Description && row.row.version != version(view)? {
            return Err(ApplyError::Stale {
                current: json!({"version":row.row.version,"fields":current}),
            });
        }
        Ok(Validated {
            version: Some(row.row.version),
            fields: current.keys().cloned().collect(),
            field_classes: classes,
            current,
            policy_floor: None,
            acl: None,
        })
    }
    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?.approved(call.view.proposer.clone());
        // GitHub is read before the transaction opens; the payload's snapshot is display only.
        let fresh = if self.kind == Kind::Link {
            self.fresh_pull_request(&s, cx, call).await?
        } else {
            None
        };
        let mut tx = s
            .begin(&s.actor_cx(cx).map_err(|e| failure(e.into()))?)
            .await
            .map_err(failure)?;
        let (fence, result) = ledger::lock(&mut tx, call.view.id.as_uuid(), "apply")
            .await
            .map_err(unknown)?;
        if let Some(result) = result {
            return serde_json::from_value(result).map_err(unknown);
        }
        if attempt(call.attempt) <= fence {
            return Err(ApplyError::Fenced);
        }
        let row = self.read(&s, &mut tx, cx, call.view, false).await?;
        require_row(cx, Action::Write, &row.row).map_err(|e| failure(e.into()))?;
        let key = row.row.key();
        let (task, inverse) = match self.kind {
            Kind::Update => {
                let patch = patch(call.view, call.edits)?;
                let before = row.task().map_err(|e| failure(e.into()))?;
                let mut inverse = patch_values(&before, &patch);
                if patch.get("status").is_some() || patch.get("cancel_reason").is_some() {
                    inverse.insert("cancel_reason".into(), json!(before.cancel_reason));
                    inverse.insert(
                        "_workflow".into(),
                        json!(PatchUndo {
                            workflow: row.row.workflow().map_err(|e| failure(e.into()))?,
                            rank: row.row.rank.clone()
                        }),
                    );
                }

                let task = s
                    .update_in(
                        &mut tx,
                        cx,
                        repo::Which::Id(row.row.id),
                        parse(patch)?,
                        Some(version(call.view)?),
                        None,
                    )
                    .await
                    .map_err(failure)?
                    .task;
                if before.type_key != task.type_key {
                    // The old type's fields in the task's own project.
                    let defs = s
                        .field_set(&mut tx, row.row.platform_project_id, &before.type_key)
                        .await
                        .map_err(failure)?;
                    let mapped = defs
                        .iter()
                        .map(|field| field.key.as_str())
                        .collect::<Vec<_>>();
                    let mut custom = before.custom.clone();
                    for key in task
                        .custom
                        .keys()
                        .filter(|key| mapped.contains(&key.as_str()))
                    {
                        custom.entry(key.clone()).or_insert(Value::Null);
                    }
                    inverse.insert("custom".into(), Value::Object(custom));
                    if before.description_md != task.description_md {
                        inverse.insert("_description".into(), json!(before.description_md));
                    }
                }
                (task, Value::Object(inverse))
            }
            Kind::Description => {
                if call.edits.is_some() {
                    return Err(refused(
                        ErrorCode::ValidationFailed,
                        "description operations must be approved as proposed",
                    ));
                }
                let edit = description(call.view)?;
                s.description_operations_in(&mut tx, cx, &key, edit.ops, edit.replace_all)
                    .await
                    .map(|(done, inverse)| (done.task, inverse))
                    .map_err(|error| match error {
                        Failure::Tool(_) => ApplyError::Stale {
                            current: json!({"description_rev":row.row.description_rev}),
                        },
                        other => failure(other),
                    })?
            }
            Kind::Link => {
                if let Some(mut pr) = self.pr_payload(call.view, call.edits)? {
                    // From here on the snapshot is what GitHub said just now, never the payload's.
                    pr.snapshot = fresh;
                    self.apply_pr(&s, &mut tx, cx, &key, &pr, version(call.view)?)
                        .await?
                } else {
                    let input = self.link_payload(call.view, call.edits)?;
                    Box::pin(s.link_in(&mut tx, cx, &key, &input, version(call.view)?))
                        .await
                        .map_err(failure)?
                }
            }
        };
        let applied = Applied {
            version: Some(task.version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse,
        };
        let value = serde_json::to_value(&applied).map_err(unknown)?;
        ledger::record(&mut tx, call.view.id.as_uuid(), "apply", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(applied)
    }
    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(failure)?;
        let (fence, result) = ledger::lock(&mut tx, call.view.id.as_uuid(), "revert")
            .await
            .map_err(unknown)?;
        if let Some(result) = result {
            return serde_json::from_value(result).map_err(unknown);
        }
        if attempt(call.attempt) <= fence {
            return Err(ApplyError::Fenced);
        }
        let row = self
            .read(&s, &mut tx, cx, call.view, self.kind == Kind::Description)
            .await?;
        require_row(cx, Action::Write, &row.row).map_err(|e| failure(e.into()))?;
        // A gate already decided the policy; fresh calls authorize fields with the reviewer.
        let s = s.approved(cx.actor().clone());
        let conflict = || ApplyError::Conflict {
            current: json!({"version":row.row.version,"description_rev":row.row.description_rev}),
        };
        let version = match self.kind {
            Kind::Update => {
                if Some(row.row.version) != call.applied.version {
                    return Err(conflict());
                }
                let mut inverse_view = call.view.clone();
                let mut inverse = call.applied.inverse.clone();
                let description = inverse
                    .as_object_mut()
                    .and_then(|values| values.remove("_description"));
                let workflow = inverse
                    .as_object_mut()
                    .and_then(|values| values.remove("_workflow"))
                    .map(parse)
                    .transpose()?;
                let s = s.restoring_patch(workflow);
                inverse_view.payload = json!({"patch":inverse});
                inverse_view.edits = None;
                let patch = patch(&inverse_view, None)?;
                let mut task = s
                    .update_in(
                        &mut tx,
                        cx,
                        repo::Which::Id(row.row.id),
                        parse(patch)?,
                        call.applied.version,
                        None,
                    )
                    .await
                    .map_err(|error| match error {
                        Failure::Stale { current, .. } => ApplyError::Conflict {
                            current: json!({"version":current.version}),
                        },
                        Failure::Restart | Failure::Db(wrapt_db::DbError::Conflict { .. }) => {
                            ApplyError::Conflict { current: json!({}) }
                        }
                        other => failure(other),
                    })?
                    .task;
                if let Some(markdown) = description
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .filter(|text| *text != task.description_md)
                {
                    task = s
                        .description_in(
                            &mut tx,
                            cx,
                            repo::Which::Id(row.row.id),
                            EditDescription {
                                markdown,
                                base_rev: task.description_rev,
                            },
                            Some(task.version),
                            None,
                        )
                        .await
                        .map_err(failure)?
                        .task;
                }
                task.version
            }
            Kind::Description => {
                if call.applied.inverse["applied_rev"] != json!(row.row.description_rev) {
                    return Err(conflict());
                }
                let markdown = call.applied.inverse["before_md"].as_str().ok_or_else(|| {
                    refused(ErrorCode::ValidationFailed, "invalid description inverse")
                })?;
                s.description_in(
                    &mut tx,
                    cx,
                    repo::Which::Id(row.row.id),
                    EditDescription {
                        markdown: markdown.into(),
                        base_rev: row.row.description_rev,
                    },
                    Some(row.row.version),
                    None,
                )
                .await
                .map_err(failure)?
                .task
                .version
            }
            Kind::Link => Box::pin(self.revert_link(&s, &mut tx, cx, &row, call)).await?,
        };
        let reverted = Reverted {
            version: Some(version),
            at: cx.now(),
        };
        let value = serde_json::to_value(&reverted).map_err(unknown)?;
        ledger::record(&mut tx, call.view.id.as_uuid(), "revert", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(reverted)
    }
    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = |_: ApplyError| SettleError("Tasks settlement unavailable".into());
        let s = self.service().map_err(err)?;
        let cx = Ctx::system("tasks.apply", s.deps.clock.clone());
        let mut tx = crate::fence::begin(&s.deps.db, &cx)
            .await
            .map_err(|_| err(unknown(())))?;
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = ledger::lock(&mut tx, id.as_uuid(), name)
            .await
            .map_err(|_| err(unknown(())))?;
        if let Some(value) = value {
            return match op {
                Operation::Apply => serde_json::from_value(value).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(value).map(Settled::Reverted),
            }
            .map_err(|_| err(unknown(())));
        }
        ledger::fence(&mut tx, id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err(unknown(())))?;
        tx.commit().await.map_err(|_| err(unknown(())))?;
        Ok(Settled::NotApplied)
    }
    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        let mut tx = s.begin(cx).await.map_err(failure)?;
        let row = self.read(&s, &mut tx, cx, view, false).await?;
        match self.kind {
            Kind::Update => {
                let effective = patch(view, view.edits.as_ref())?;
                let mut original = view.clone();
                original.edits = None;
                let proposed = patch(&original, None)?;
                let live = patch_values(&row.task().map_err(|e| failure(e.into()))?, &effective);
                let rows: Vec<DiffRow> = effective
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(field, after)| {
                        let before = view
                            .applied
                            .as_ref()
                            .and_then(|a| a.inverse.get(field))
                            .or_else(|| view.validated.as_ref().and_then(|v| v.get(field)))
                            .or_else(|| {
                                view.payload["changes"]
                                    .as_array()
                                    .and_then(|changes| {
                                        changes.iter().find(|change| change["field"] == *field)
                                    })
                                    .and_then(|change| change.get("before"))
                            })
                            .or_else(|| live.get(field))
                            .cloned()
                            .unwrap_or(Value::Null);
                        let edited = view.edits.as_ref().is_some_and(|e| e.get(field).is_some());
                        DiffRow {
                            field: field.clone(),
                            label: field.replace('_', " "),
                            value_type: field_type(field),
                            before,
                            after: after.clone(),
                            source: None,
                            confidence: None,
                            edited: Some(edited),
                            proposed: if edited {
                                proposed.get(field).cloned()
                            } else {
                                None
                            },
                        }
                    })
                    .collect();
                Ok(DiffDoc::EntityPatch { rows })
            }
            Kind::Description => {
                let before = view
                    .applied
                    .as_ref()
                    .and_then(|a| a.inverse["before_md"].as_str())
                    .or_else(|| {
                        view.validated
                            .as_ref()
                            .and_then(|v| v["description"].as_str())
                    })
                    .or_else(|| view.payload["before_md"].as_str())
                    .unwrap_or(&row.row.description_md)
                    .to_owned();
                let after = if let Some(after) = view
                    .applied
                    .as_ref()
                    .and_then(|a| a.inverse["after_md"].as_str())
                {
                    after.to_owned()
                } else {
                    self.preview(&s, &mut tx, cx, &row, view)
                        .await
                        .or_else(|_| {
                            view.payload["after_md"]
                                .as_str()
                                .map(str::to_owned)
                                .ok_or_else(|| ApplyError::Stale {
                                    current: json!({"description_rev":row.row.description_rev}),
                                })
                        })?
                };
                Ok(DiffDoc::LongText {
                    field: "description".into(),
                    before_md: before,
                    after_md: after,
                    proposed_md: None,
                })
            }
            Kind::Link => self.link_diff(&s, &mut tx, cx, view).await,
        }
    }
}
