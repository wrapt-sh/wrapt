//! MCP transactions: request replay, source limits and proposal-author attribution.

use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use wrapt_core::{Actor, ErrorCode};
use wrapt_mcp_api::ToolError;

pub(crate) fn tool_error(error: Failure) -> ToolError {
    match error {
        Failure::Tool(error) => error,
        Failure::Limited(seconds) => ToolError::new(
            ErrorCode::RateLimited,
            "at most 20 task creates per minute per agent source",
        )
        .with_hint(format!("retry in {seconds} seconds")),
        other => TasksError::from(other).into(),
    }
}

pub(crate) fn invalid_tool(message: &str) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

pub(crate) fn actor_key(cx: &Ctx) -> String {
    match cx.actor() {
        Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
        _ => cx.actor().user_id().to_string(),
    }
}

pub(crate) fn request_hash(tool: &str, args: &Value) -> Result<String, ToolError> {
    let bytes = serde_json::to_vec(&(tool, args)).map_err(|_| invalid_tool("invalid request"))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

#[derive(Clone)]
pub(crate) struct ToolRequest {
    pub(crate) actor: String,
    pub(crate) key: String,
    pub(crate) tool: &'static str,
    pub(crate) hash: String,
}

impl ToolRequest {
    pub(crate) fn new(cx: &Ctx, tool: &'static str, args: &Value) -> Result<Self, ToolError> {
        let key = args["idempotency_key"]
            .as_str()
            .filter(|s| (1..=200).contains(&s.chars().count()))
            .ok_or_else(|| invalid_tool("idempotency_key must contain 1 to 200 characters"))?;
        Ok(Self {
            actor: actor_key(cx),
            key: key.into(),
            tool,
            hash: request_hash(tool, args)?,
        })
    }

    pub(crate) async fn replay(&self, tx: &mut Tx) -> Result<Option<Value>, Failure> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("tasks.request:{}:{}", self.actor, self.key))
            .execute(&mut **tx)
            .await?;
        let row: Option<(String,String,Value)> = sqlx::query_as("SELECT tool,request_hash,result FROM tasks.tool_request WHERE actor_key=$1 AND idempotency_key=$2")
            .bind(&self.actor).bind(&self.key).fetch_optional(&mut **tx).await?;
        match row {
            Some((tool, hash, value)) if tool == self.tool && hash == self.hash => Ok(Some(value)),
            Some(_) => Err(Failure::Tool(ToolError::new(
                ErrorCode::IdempotencyKeyReused,
                "the idempotency key was used for a different request",
            ))),
            None => Ok(None),
        }
    }

    pub(crate) async fn record(&self, tx: &mut Tx, cx: &Ctx, value: &Value) -> Result<(), Failure> {
        sqlx::query("INSERT INTO tasks.tool_request (actor_key,idempotency_key,tool,request_hash,result,created_at) VALUES ($1,$2,$3,$4,$5,$6)")
            .bind(&self.actor).bind(&self.key).bind(self.tool).bind(&self.hash).bind(value).bind(cx.now()).execute(&mut **tx).await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DescriptionOp {
    StrReplace { old: String, new: String },
    Insert { after: String, markdown: String },
    Append { markdown: String },
    ReplaceAll { markdown: String, base_rev: i64 },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaceAll {
    pub(crate) markdown: String,
    pub(crate) base_rev: i64,
}

/// Resolves targeted operations against the current text, never a submit-time snapshot.
pub(crate) fn description_ops(current: &str, ops: &[DescriptionOp]) -> Result<String, ToolError> {
    let mut text = current.to_owned();
    for op in ops {
        match op {
            DescriptionOp::StrReplace { old, new } => {
                if old.is_empty() || text.match_indices(old).count() != 1 {
                    return Err(ToolError::new(
                        ErrorCode::Conflict,
                        "str_replace must match exactly once in the current description",
                    ));
                }
                text = text.replacen(old, new, 1);
            }
            DescriptionOp::Append { markdown } => text.push_str(markdown),
            DescriptionOp::Insert { after, markdown } => {
                let at = if let Some(at) = heading_section_end(&text, after)? {
                    at
                } else {
                    let hits: Vec<_> = text
                        .match_indices(after)
                        .map(|(offset, _)| offset)
                        .collect();
                    let [start] = hits.as_slice() else {
                        return Err(ToolError::new(
                            ErrorCode::Conflict,
                            "insert anchor must match exactly once",
                        ));
                    };
                    start + after.len()
                };
                text.insert_str(at, markdown);
            }
            DescriptionOp::ReplaceAll { .. } => {
                return Err(invalid_tool("replace_all must be the only operation"));
            }
        }
    }
    Ok(text)
}

/// Heading text targets the end of that heading's section, including its subheadings.
fn heading_section_end(text: &str, anchor: &str) -> Result<Option<usize>, ToolError> {
    let mut headings = Vec::new();
    let mut offset = 0;
    let mut fence: Option<char> = None;
    for line in text.split_inclusive('\n') {
        let content = line.trim();
        if content.starts_with("```") || content.starts_with("~~~") {
            let marker = content.chars().next();
            if fence == marker {
                fence = None;
            } else if fence.is_none() {
                fence = marker;
            }
        } else if fence.is_none() {
            let depth = content.chars().take_while(|c| *c == '#').count();
            if (1..=6).contains(&depth) && content.as_bytes().get(depth) == Some(&b' ') {
                let title = content[depth..].trim().trim_end_matches('#').trim_end();
                headings.push((offset, depth, title, content));
            }
        }
        offset += line.len();
    }
    let matches = headings
        .iter()
        .enumerate()
        .filter(|(_, (_, _, title, line))| *title == anchor || *line == anchor)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [] => Ok(None),
        [index] => Ok(Some(
            headings
                .iter()
                .skip(index + 1)
                .find(|(_, level, _, _)| *level <= headings[*index].1)
                .map_or(text.len(), |(offset, _, _, _)| *offset),
        )),
        _ => Err(ToolError::new(
            ErrorCode::Conflict,
            "insert heading must match exactly once",
        )),
    }
}

/// Status edits also overwrite derived timestamps and the rank in the previous column.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PatchUndo {
    pub(crate) workflow: workflow::State,
    pub(crate) rank: String,
}

impl Service {
    /// The handler authorizes with the reviewer but stamps the proposer on rows and events.
    pub(crate) fn approved(&self, author: Actor) -> Self {
        let mut service = self.clone();
        service.author = Some(author);
        service
    }

    /// Restores a removed relation with its original identity and metadata, before emitting it.
    pub(crate) fn restoring_relation(&self, relation: Relation) -> Self {
        let mut service = self.clone();
        service.relation_restore = Some(relation);
        service
    }

    /// Supplies the stored dependent values of a status inverse to the normal writing path.
    pub(crate) fn restoring_patch(&self, undo: Option<PatchUndo>) -> Self {
        let mut service = self.clone();
        service.patch_undo = undo;
        service
    }

    /// A service whose writes carry the causing event and, for a status move, the automation's
    /// cause (GitHub rules, ADR-0035). Other callers never set either.
    pub(crate) fn with_automation(
        &self,
        causation_id: Option<Uuid>,
        cause: Option<wrapt_tasks_api::StatusCause>,
    ) -> Self {
        let mut service = self.clone();
        service.causation_id = causation_id;
        service.status_cause = cause;
        service
    }

    /// A service whose next update also moves `source_ref` to `reference` (the CRM merge
    /// consumer, CC6 D13).
    pub(crate) fn with_crm_source(&self, reference: String) -> Self {
        let mut service = self.clone();
        service.crm_source = Some(reference);
        service
    }

    pub(crate) fn actor_cx(&self, cx: &Ctx) -> Result<Ctx, TasksError> {
        let Some(author) = &self.author else {
            return Ok(cx.clone());
        };
        let mut principal = cx.principal().clone();
        principal.user_id = author.user_id();
        Ctx::builder(author.clone(), principal, self.deps.clock.clone())
            .correlation_id(cx.correlation_id())
            .build()
            .map_err(unavailable)
    }

    pub(crate) fn agent_write(
        &self,
        cx: &Ctx,
        expected: Option<Version>,
    ) -> Result<(), TasksError> {
        if self.author.is_some() {
            Ok(())
        } else {
            super::agent_write(cx, expected)
        }
    }

    pub(crate) fn stamp(&self, r: &mut TaskRow, cx: &Ctx) -> Result<(), TasksError> {
        stamp(r, &self.actor_cx(cx)?)
    }
    pub(super) fn person_edited(&self, cx: &Ctx, r: &mut TaskRow) -> Result<(), TasksError> {
        producer::person_edited(&self.actor_cx(cx)?, r)
    }

    pub(super) async fn create_limit(&self, tx: &mut Tx, cx: &Ctx) -> Result<(), Failure> {
        let Actor::Agent { agent, .. } = cx.actor() else {
            return Ok(());
        };
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("tasks.create:{}", agent.reference))
            .execute(&mut **tx)
            .await?;
        let (count,seconds):(i64,Option<i64>)=sqlx::query_as("SELECT count(*), ceil(EXTRACT(EPOCH FROM (min(created_at) + INTERVAL '60 seconds' - $2)))::bigint FROM tasks.task WHERE created_via->'agent'->>'ref'=$1 AND created_at > $2 - INTERVAL '60 seconds'")
            .bind(agent.reference.to_string()).bind(cx.now()).fetch_one(&mut **tx).await?;
        if count >= 20 {
            return Err(Failure::Limited(
                u64::try_from(seconds.unwrap_or(60).max(1)).unwrap_or(60),
            ));
        }
        Ok(())
    }

    pub(crate) async fn description_operations_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        ops: Vec<DescriptionOp>,
        replace: Option<ReplaceAll>,
    ) -> Result<(repo::Done, Value), Failure> {
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let current = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        require_row(cx, Action::Write, &current.row)?;
        self.project_writable(cx, current.row.platform_project_id)
            .await?;
        let before = current.row.description_md.clone();
        let before_rev = current.row.description_rev;
        if replace.is_some() && !ops.is_empty() {
            return Err(Failure::Tool(invalid_tool("choose ops or replace_all")));
        }
        let replacement = match ops.as_slice() {
            [DescriptionOp::ReplaceAll { markdown, base_rev }] if replace.is_none() => {
                Some(ReplaceAll {
                    markdown: markdown.clone(),
                    base_rev: *base_rev,
                })
            }
            _ => replace,
        };
        let input = if let Some(replacement) = replacement {
            EditDescription {
                markdown: replacement.markdown,
                base_rev: replacement.base_rev,
            }
        } else {
            if ops.is_empty() {
                return Err(Failure::Tool(invalid_tool(
                    "supply description operations or replace_all",
                )));
            }
            EditDescription {
                markdown: description_ops(&before, &ops).map_err(Failure::Tool)?,
                base_rev: before_rev,
            }
        };
        let done = self
            .description_in(tx, cx, which, input, Some(current.row.version), None)
            .await?;
        let inverse = json!({"before_md":before,"before_rev":before_rev,"applied_rev":done.task.description_rev,"after_md":done.task.description_md});
        Ok((done, inverse))
    }
}
