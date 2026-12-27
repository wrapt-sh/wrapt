//! Link inverses identify the edge actually created or removed, including applied no-ops.
use super::*;
use crate::service::tool_links::{LinkInput, link_value};
use std::collections::HashSet;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_graph::{Access, LinkSource, NewLink, ResolveState};

fn source_reference(link: &Value) -> Option<Ref> {
    link["source"]
        .as_str()
        .filter(|source| !source.starts_with("mention:") && !source.starts_with("fk:"))
        .and_then(|source| source.parse().ok())
}

/// A `kind: pull_request` proposal. The `snapshot` is what the proposer saw: display only.
/// Approval reads the pull request again and writes only what GitHub says (plan D11).
pub(super) struct PrPayload {
    op: String,
    url: crate::github::url::PullRequestUrl,
    closing: Option<bool>,
    pub(super) snapshot: Option<Value>,
}

impl PrPayload {
    fn label(&self) -> String {
        format!("{}#{}", self.url.repository, self.url.number)
    }
}

fn describe(
    repository: &str,
    number: impl std::fmt::Display,
    title: Option<&str>,
    state: Option<&str>,
) -> String {
    let title = title.filter(|t| !t.is_empty()).unwrap_or("(no title)");
    match state {
        Some(state) => format!("{repository}#{number} {title} ({state})"),
        None => format!("{repository}#{number} {title}"),
    }
}

impl Handler {
    /// The pull-request form of a link proposal, or `None` for the other kinds.
    pub(super) fn pr_payload(
        &self,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Option<PrPayload>, ApplyError> {
        if view.payload["kind"] != "pull_request" {
            return Ok(None);
        }
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "link operations must be approved as proposed",
            ));
        }
        let op = view.payload["op"].as_str().unwrap_or_default();
        if !["add", "remove"].contains(&op) {
            return Err(refused(
                ErrorCode::Forbidden,
                "unsupported task link operation",
            ));
        }
        let url = view.payload["target"]
            .as_str()
            .and_then(|target| crate::github::url::parse(target).ok())
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid pull request URL"))?;
        let closing = view.payload["closing"].as_bool();
        let snapshot = view
            .payload
            .get("pull_request")
            .filter(|v| !v.is_null())
            .cloned();
        Ok(Some(PrPayload {
            op: op.into(),
            url,
            closing,
            snapshot,
        }))
    }

    /// The pull request as GitHub has it now, for an `add` that still needs to be applied.
    /// Nothing is read for a recorded or fenced attempt, so a replay never depends on GitHub.
    pub(super) async fn fresh_pull_request(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Option<Value>, ApplyError> {
        let Some(pr) = self.pr_payload(call.view, call.edits)? else {
            return Ok(None);
        };
        if pr.op != "add" {
            return Ok(None);
        }
        let mut peek = s
            .begin(&s.actor_cx(cx).map_err(|e| failure(e.into()))?)
            .await
            .map_err(failure)?;
        let (fence, result) = ledger::lock(&mut peek, call.view.id.as_uuid(), "apply")
            .await
            .map_err(unknown)?;
        drop(peek);
        if result.is_some() || attempt(call.attempt) <= fence {
            return Ok(None);
        }
        match s
            .read_pull_request_snapshot(cx, &pr.url.repository, pr.url.number)
            .await
        {
            Ok(snapshot) => Ok(Some(snapshot)),
            Err(Failure::Error(
                wrapt_tasks_api::TasksError::ProviderUnavailable
                | wrapt_tasks_api::TasksError::Unavailable,
            )) => Err(ApplyError::Unknown(
                "GitHub could not be read; approve again to retry".into(),
            )),
            Err(other) => Err(failure(other)),
        }
    }

    pub(super) async fn apply_pr(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        pr: &PrPayload,
        expected: Version,
    ) -> Result<(wrapt_tasks_api::Task, Value), ApplyError> {
        let inverse = if pr.op == "add" {
            let snapshot = pr.snapshot.as_ref().ok_or_else(|| unknown(()))?;
            let done = s
                .link_pr_snapshot_in(tx, cx, key, snapshot, pr.closing, Some(expected))
                .await
                .map_err(failure)?;
            // An add that changed nothing is left as it is by a revert.
            let undo = crate::github::link::AddUndo::new(done.before.as_ref(), &done.link);
            json!({"pr":true,"op":"add","noop":undo.is_noop(),"link_id":done.link.id,"repo_id":done.link.repo_id,"number":done.link.number,"generation":done.link.generation,"undo":undo})
        } else {
            let link = s
                .unlink_pr_in(
                    tx,
                    cx,
                    key,
                    &pr.url.repository,
                    pr.url.number,
                    Some(expected),
                )
                .await
                .map_err(failure)?;
            let stored = crate::github::store::link_by_id(tx, link.id)
                .await
                .map_err(failure)?
                .ok_or_else(|| unknown(()))?;
            json!({"pr":true,"op":"remove","noop":false,"link_id":link.id,"repo_id":link.repo_id,"number":link.number,"generation":stored.generation})
        };
        let which =
            repo::parse_key(key).ok_or_else(|| refused(ErrorCode::NotFound, "task not found"))?;
        let task = repo::read(tx, &s.deps.graph, cx.principal(), which, false, false)
            .await
            .map_err(failure)?
            .task()
            .map_err(|e| failure(e.into()))?;
        Ok((task, inverse))
    }

    async fn pr_diff(
        &self,
        s: &Service,
        tx: &mut Tx,
        view: &ProposalView,
        pr: &PrPayload,
    ) -> Result<DiffDoc, ApplyError> {
        let task_id = super::target(view)?.id;
        let current = s
            .find_live_pr(tx, task_id, &pr.url.repository, pr.url.number)
            .await
            .map_err(failure)?;
        let before = current.as_ref().map_or(Value::Null, |link| {
            json!(describe(
                &link.repo_full_name,
                link.number.unwrap_or_default(),
                link.title.as_deref(),
                Some(&link.state)
            ))
        });
        let after = if pr.op == "add" {
            // The repository and number come from the URL (authoritative). The snapshot is what
            // the proposer saw: its title is a display hint, its state is never shown.
            let title = pr
                .snapshot
                .as_ref()
                .and_then(|snapshot| snapshot["title"].as_str());
            let mut text = describe(&pr.url.repository, pr.url.number, title, None);
            if pr.closing == Some(false) {
                text.push_str(", related only");
            }
            json!(text)
        } else {
            Value::Null
        };
        Ok(DiffDoc::EntityPatch {
            rows: vec![DiffRow {
                field: "code_links".into(),
                label: if pr.op == "add" {
                    format!("Link pull request {}", pr.label())
                } else {
                    format!("Unlink pull request {}", pr.label())
                },
                value_type: DiffValueType::Text,
                before,
                after,
                source: None,
                confidence: None,
                edited: Some(false),
                proposed: None,
            }],
        })
    }

    async fn revert_pr(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &repo::Record,
        inverse: &Value,
    ) -> Result<Version, ApplyError> {
        let conflict = || ApplyError::Conflict {
            current: json!({"version":row.row.version}),
        };
        require_row(cx, Action::Write, &row.row).map_err(|e| failure(e.into()))?;
        if inverse["noop"] == true {
            return Ok(row.row.version);
        }
        let link_id: Uuid = parse(inverse["link_id"].clone())?;
        match inverse["op"].as_str() {
            // Reverting an add unlinks. The status the link caused is not undone, as for
            // an ordinary unlink.
            Some("add") => {
                // The row id survives an unlink and a relink; the generation does not. The
                // choices the add wrote must still stand, or someone else changed the link.
                let undo: crate::github::link::AddUndo = parse(inverse["undo"].clone())?;
                if !s
                    .undo_pr_add_in(tx, cx, row.row.id, link_id, &undo)
                    .await
                    .map_err(failure)?
                {
                    return Err(conflict());
                }
            }
            // Reverting a remove revives the row the unlink tombstoned.
            Some("remove") => {
                let (repo_id, number): (i64, i32) = (
                    parse(inverse["repo_id"].clone())?,
                    parse(inverse["number"].clone())?,
                );
                if !s
                    .revive_link_in(
                        tx,
                        cx,
                        row.row.id,
                        repo_id,
                        number,
                        link_id,
                        parse(inverse["generation"].clone())?,
                    )
                    .await
                    .map_err(failure)?
                {
                    return Err(conflict());
                }
            }
            _ => return Err(refused(ErrorCode::ValidationFailed, "invalid link inverse")),
        }
        Ok(repo::read(
            tx,
            &s.deps.graph,
            cx.principal(),
            repo::Which::Id(row.row.id),
            false,
            false,
        )
        .await
        .map_err(failure)?
        .row
        .version)
    }

    pub(super) fn link_payload(
        &self,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<LinkInput, ApplyError> {
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "link operations must be approved as proposed",
            ));
        }
        let input: LinkInput = parse(
            json!({"op":view.payload["op"],"kind":view.payload["kind"],"target":view.payload["target"]}),
        )?;
        if !["add", "remove"].contains(&input.op.as_str())
            || ![
                "blocks",
                "duplicate_of",
                "relates_to",
                "discussed_in",
                "about",
                "works_on",
            ]
            .contains(&input.kind.as_str())
        {
            return Err(refused(
                ErrorCode::Forbidden,
                "unsupported task link operation",
            ));
        }
        Ok(input)
    }
    /// The task's live code links, in the compact form a proposal's current values carry.
    pub(super) async fn current_code_links(
        &self,
        tx: &mut Tx,
        task_id: Uuid,
    ) -> Result<Value, ApplyError> {
        let links = crate::github::store::task_links(tx, task_id)
            .await
            .map_err(failure)?;
        Ok(Value::Array(
            links
                .iter()
                .map(|l| json!({"id":l.id,"kind":l.kind,"repository":l.repo_full_name,"number":l.number,"branch":l.branch,"state":l.state,"closing":l.closing}))
                .collect(),
        ))
    }
    pub(super) async fn current_links(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Value, ApplyError> {
        let mut query = wrapt_graph::LinksQuery {
            limit: wrapt_graph::LinksQuery::MAX_LIMIT,
            ..Default::default()
        };
        let mut links = Vec::new();
        loop {
            let page = s
                .deps
                .graph
                .links(tx, cx.principal(), id, &query)
                .await
                .map_err(|e| failure(e.into()))?;
            links.extend(page.items.iter().map(|item|json!({"id":item.link_id,"kind":item.kind,"source":item.source,"target":item.other.canonical_ref})));
            match page.next {
                Some(cursor) => query.after = Some(cursor),
                None => break,
            }
        }
        Ok(Value::Array(links))
    }
    pub(super) async fn validate_link(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Vec<wrapt_core::principal::DataClass>, ApplyError> {
        if self.pr_payload(view, view.edits.as_ref())?.is_some() {
            // The pull request is not a graph entity; the task's own class is checked by the caller.
            return Ok(Vec::new());
        }
        let input = self.link_payload(view, view.edits.as_ref())?;
        let reference = input
            .target
            .parse()
            .map_err(|_| refused(ErrorCode::NotFound, "link target not found"))?;
        let target = s
            .deps
            .graph
            .resolve_one(tx, cx.principal(), &reference)
            .await
            .map_err(|e| failure(e.into()))?;
        if !matches!(
            target.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        ) {
            return Err(refused(ErrorCode::NotFound, "link target not found"));
        }
        if input.kind == "works_on" {
            let wrapt_core::Actor::Agent { agent, .. } = &view.proposer else {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "works_on requires a calling thread",
                ));
            };
            if agent.kind != wrapt_core::actor::AgentKind::Thread
                || Some(super::target(view)?.id) != target.id
            {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "works_on links the calling thread to this task",
                ));
            }
        }
        let id = target
            .id
            .ok_or_else(|| refused(ErrorCode::NotFound, "link target not found"))?;
        let rows = s
            .deps
            .graph
            .entity_acl(tx, cx.principal(), &[id])
            .await
            .map_err(|e| failure(e.into()))?;
        Ok(rows
            .into_values()
            .flat_map(|row| row.classes.iter())
            .collect())
    }
    pub(super) async fn link_diff(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        if let Some(pr) = self.pr_payload(view, view.edits.as_ref())? {
            return self.pr_diff(s, tx, view, &pr).await;
        }
        self.validate_link(s, tx, cx, view).await?;
        let input = self.link_payload(view, view.edits.as_ref())?;
        let before = view
            .applied
            .as_ref()
            .map(|a| a.inverse.clone())
            .or_else(|| {
                view.validated
                    .as_ref()
                    .and_then(|v| v.get("links").cloned())
            })
            .unwrap_or(Value::Null);
        let before = match before {
            Value::Array(links) => {
                let links: Vec<_> = links
                    .into_iter()
                    .filter_map(|link| {
                        let target = link["target"].as_str()?.parse::<Ref>().ok()?;
                        // Graph sources are provenance labels (user, agent, ...); only a
                        // source that names an entity is another endpoint to authorize.
                        let source = source_reference(&link);
                        Some((link, target, source))
                    })
                    .collect();
                let refs: Vec<_> = links
                    .iter()
                    .flat_map(|(_, target, source)| Some(target).into_iter().chain(source.as_ref()))
                    .cloned()
                    .collect();
                let visible: HashSet<_> = s
                    .deps
                    .graph
                    .resolve(tx, cx.principal(), &refs)
                    .await
                    .map_err(|e| failure(e.into()))?
                    .into_iter()
                    .filter(|item| {
                        matches!(
                            item.state,
                            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
                        )
                    })
                    .map(|item| item.reference)
                    .collect();
                Value::Array(
                    links
                        .into_iter()
                        .filter(|(_, target, source)| {
                            visible.contains(target)
                                && source
                                    .as_ref()
                                    .is_none_or(|source| visible.contains(source))
                        })
                        .map(|(link, _, _)| link)
                        .collect(),
                )
            }
            Value::Object(_) => {
                let mut refs: Vec<Ref> = [
                    &before["target"],
                    &before["relation_value"]["from"],
                    &before["relation_value"]["to"],
                ]
                .into_iter()
                .filter_map(|value| value.as_str().and_then(|reference| reference.parse().ok()))
                .collect();
                refs.extend(source_reference(&before));
                let resolved = s
                    .deps
                    .graph
                    .resolve(tx, cx.principal(), &refs)
                    .await
                    .map_err(|e| failure(e.into()))?;
                let ids: Vec<Uuid> = [&before["from"], &before["to"], &before["link"]["other"]]
                    .into_iter()
                    .filter_map(|value| value.as_str().and_then(|id| id.parse().ok()))
                    .collect();
                let visible = s
                    .deps
                    .graph
                    .entity_acl(tx, cx.principal(), &ids)
                    .await
                    .map_err(|e| failure(e.into()))?;
                // An inverse also carries nested references and edge identities. Hide the
                // whole snapshot if any endpoint is unreadable, without changing the ledger.
                if resolved.iter().all(|item| {
                    matches!(
                        item.state,
                        ResolveState::Active | ResolveState::Archived | ResolveState::Merged
                    )
                }) && ids.iter().all(|id| visible.contains_key(id))
                {
                    before
                } else {
                    Value::Null
                }
            }
            _ => Value::Null,
        };
        Ok(DiffDoc::EntityPatch {
            rows: vec![DiffRow {
                field: "links".into(),
                label: if input.op == "add" && input.kind == "duplicate_of" {
                    "Links (duplicate cancellation and subscription moves cannot be reverted)"
                        .into()
                } else {
                    "Links".into()
                },
                value_type: DiffValueType::Refs,
                before,
                after: json!({"op":input.op,"kind":input.kind,"target":input.target}),
                source: None,
                confidence: None,
                edited: Some(false),
                proposed: None,
            }],
        })
    }
    pub(super) async fn revert_link(
        &self,
        s: &Service,
        tx: &mut Tx,
        cx: &Ctx,
        row: &repo::Record,
        call: &RevertCall<'_>,
    ) -> Result<Version, ApplyError> {
        let inverse = &call.applied.inverse;
        if inverse["pr"] == true {
            let row = repo::read(
                tx,
                &s.deps.graph,
                cx.principal(),
                repo::Which::Id(row.row.id),
                false,
                true,
            )
            .await
            .map_err(failure)?;
            return self.revert_pr(s, tx, cx, &row, inverse).await;
        }
        // Relation writes take both task locks in UUID order, as the ordinary service does.
        // Generic graph edges write only the source task, which is re-read under its row lock.
        let locked = if inverse["relation"] == true && inverse["noop"] != true {
            let reference = inverse["target"]
                .as_str()
                .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid link inverse"))?;
            let target = repo::read(
                tx,
                &s.deps.graph,
                cx.principal(),
                repo::parse_key(reference)
                    .ok_or_else(|| refused(ErrorCode::NotFound, "link target not found"))?,
                false,
                false,
            )
            .await
            .map_err(failure)?;
            let records = repo::lock_many(
                tx,
                &s.deps.graph,
                cx.principal(),
                &[row.row.id, target.row.id],
            )
            .await
            .map_err(failure)?;
            records
                .into_iter()
                .find(|record| record.row.id == row.row.id)
                .ok_or_else(|| refused(ErrorCode::NotFound, "task not found"))?
        } else {
            repo::read(
                tx,
                &s.deps.graph,
                cx.principal(),
                repo::Which::Id(row.row.id),
                false,
                true,
            )
            .await
            .map_err(failure)?
        };
        let row = &locked;
        require_row(cx, Action::Write, &row.row).map_err(|e| failure(e.into()))?;
        if inverse["noop"] == true {
            return Ok(row.row.version);
        }
        let kind = inverse["kind"]
            .as_str()
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid link inverse"))?;
        let op = inverse["op"]
            .as_str()
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid link inverse"))?;
        if kind == "duplicate_of" && op == "add" {
            return Err(ApplyError::Unsupported);
        }
        let conflict = || ApplyError::Conflict {
            current: json!({"version":row.row.version}),
        };
        let original_id: Uuid = parse(inverse["relation_or_link_id"].clone())?;
        if inverse["relation"] == true {
            let target_ref = inverse["target"]
                .as_str()
                .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid link inverse"))?;
            let to = repo::read(
                tx,
                &s.deps.graph,
                cx.principal(),
                repo::parse_key(target_ref).ok_or_else(conflict)?,
                false,
                false,
            )
            .await
            .map_err(failure)?;
            let stored:Option<Uuid>=sqlx::query_scalar("SELECT id FROM tasks.relation WHERE kind=$1 AND ((from_id=$2 AND to_id=$3) OR ($1='relates_to' AND from_id=$3 AND to_id=$2))")
                .bind(kind).bind(row.row.id).bind(to.row.id).fetch_optional(&mut **tx).await.map_err(unknown)?;
            let current = s
                .matching_link(tx, cx, row.row.id, to.row.id, kind, "user")
                .await
                .map_err(failure)?;
            if op == "add" {
                if stored != Some(original_id) || link_value(current.as_ref()) != inverse["link"] {
                    return Err(conflict());
                }
                let metadata: Option<(wrapt_core::Timestamp, Uuid)> =
                    sqlx::query_as("SELECT created_at,created_by FROM tasks.relation WHERE id=$1")
                        .bind(original_id)
                        .fetch_optional(&mut **tx)
                        .await
                        .map_err(unknown)?;
                if metadata.is_none_or(|(at, by)| {
                    json!(at) != inverse["relation_value"]["created_at"]
                        || json!(by) != inverse["relation_value"]["created_by"]
                }) {
                    return Err(conflict());
                }
            } else if stored.is_some() || current.is_some() {
                return Err(conflict());
            }
            let input = LinkInput {
                op: if op == "add" { "remove" } else { "add" }.into(),
                kind: kind.into(),
                target: target_ref.into(),
            };
            let service = if op == "remove" {
                s.restoring_relation(parse(inverse["relation_value"].clone())?)
            } else {
                s.clone()
            };
            let (task, _) =
                Box::pin(service.link_in(tx, cx, &row.row.key(), &input, row.row.version))
                    .await
                    .map_err(failure)?;
            return Ok(task.version);
        }
        let from: Uuid = parse(inverse["from"].clone())?;
        let to: Uuid = parse(inverse["to"].clone())?;
        let source = match inverse["source"].as_str() {
            Some("user") => LinkSource::User,
            Some("agent") => LinkSource::Agent,
            _ => return Err(refused(ErrorCode::Forbidden, "invalid link inverse source")),
        };
        let current = s
            .matching_link(tx, cx, from, to, kind, source.as_str())
            .await
            .map_err(failure)?;
        if op == "add" {
            if link_value(current.as_ref()) != inverse["link"] {
                return Err(conflict());
            }
            if !s
                .deps
                .graph
                .unlink_by_id(tx, Access::Viewer(cx.principal()), original_id)
                .await
                .map_err(|e| failure(e.into()))?
            {
                return Err(conflict());
            }
        } else {
            if current.is_some() {
                return Err(conflict());
            }
            if !s
                .deps
                .graph
                .link(
                    tx,
                    Access::Viewer(cx.principal()),
                    NewLink {
                        from,
                        to,
                        kind: kind.into(),
                        source,
                        anchor: None,
                    },
                )
                .await
                .map_err(|e| failure(e.into()))?
            {
                return Err(conflict());
            }
        }
        let mut task = row.row.clone();
        s.stamp(&mut task, cx).map_err(|e| failure(e.into()))?;
        repo::save(tx, &task).await.map_err(failure)?;
        let input = LinkInput {
            op: if op == "add" { "remove" } else { "add" }.into(),
            kind: kind.into(),
            target: inverse["target"].as_str().unwrap_or_default().into(),
        };
        s.emit_link_change(tx, cx, &task, &input, (from, to))
            .await
            .map_err(failure)?;
        Ok(task.version)
    }
}
