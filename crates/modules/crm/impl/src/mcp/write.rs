//! The write tools. Agents follow `service::agent` (the one write policy shared with REST):
//! a gated write answers like the REST `202`; people and personal access tokens apply
//! directly, as their REST calls do. Every call replays through `crm.tool_request`.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use wrapt_core::{Actor, Ctx, ErrorCode, Version};
use wrapt_crm_api::{
    AddContact, CloseDeal, CompanyPatch, CreateCompany, CrmService, ReopenDeal, SetNextAction,
    StageKind,
};
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput};

use super::{
    Tool, crm_error, failure, invalid,
    read::{company_key, deal_key},
};
use std::sync::Arc;

use crate::{
    apply::{MergeEntity, MergePayload},
    repo,
    service::{
        Service,
        agent::{Gated, Meta},
        is_agent,
        replay::{self, Enlist, Stored},
    },
};

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn expected(args: &Value) -> Option<Version> {
    args["expected_version"]
        .as_i64()
        .and_then(|n| Version::try_from(n).ok())
}

fn actor_key(cx: &Ctx) -> String {
    match cx.actor() {
        Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
        other => other.user_id().to_string(),
    }
}

/// One request's identity for replay: who, which key, which tool, which arguments.
struct Request {
    actor: String,
    key: String,
    tool: &'static str,
    hash: String,
    /// Offered to the direct service write, which records the result in its own transaction.
    enlist: Arc<Enlist>,
}

impl Request {
    fn new(cx: &Ctx, tool: &'static str, args: &Value) -> Result<Self, ToolError> {
        let key = text(args, "idempotency_key")
            .filter(|k| (1..=200).contains(&k.chars().count()))
            .ok_or_else(|| invalid("idempotency_key must contain 1 to 200 characters"))?;
        let bytes = serde_json::to_vec(&(tool, args)).map_err(|_| invalid("invalid request"))?;
        let (actor, hash) = (actor_key(cx), format!("{:x}", Sha256::digest(bytes)));
        Ok(Self {
            enlist: Arc::new(Enlist::new(
                actor.clone(),
                key.to_owned(),
                tool,
                hash.clone(),
            )),
            actor,
            key: key.to_owned(),
            tool,
            hash,
        })
    }

    /// An id for Tasks' idempotency that depends only on who asked and the key.
    fn task_request_id(&self) -> String {
        let digest = Sha256::digest(format!("{}\n{}", self.actor, self.key));
        format!("mcp-{}", &format!("{digest:x}")[..40])
    }

    async fn stored(&self, tx: &mut wrapt_db::Tx) -> Result<Option<Value>, ToolError> {
        match replay::load(tx, &self.actor, &self.key, self.tool, &self.hash)
            .await
            .map_err(|e| failure(e.into()))?
        {
            Stored::Same(value) => Ok(Some(value)),
            Stored::Reused => Err(ToolError::new(
                ErrorCode::IdempotencyKeyReused,
                "the idempotency key was used for a different request",
            )),
            Stored::Nothing => Ok(None),
        }
    }

    /// Lets the next direct service write record `render`'s result in its own transaction.
    fn arm(&self, render: replay::Render) {
        self.enlist.arm(render);
    }

    async fn replay(&self, s: &Service, cx: &Ctx) -> Result<Option<Value>, ToolError> {
        let mut tx = s.begin(cx).await.map_err(failure)?;
        let found = self.stored(&mut tx).await?;
        tx.rollback().await.map_err(|e| failure(e.into()))?;
        Ok(found)
    }

    /// Records the result; when a concurrent identical call recorded first, that result wins.
    async fn record(&self, s: &Service, cx: &Ctx, value: Value) -> Result<Value, ToolError> {
        let mut tx = s.begin_write(cx).await.map_err(failure)?;
        if let Some(first) = self.stored(&mut tx).await? {
            tx.rollback().await.map_err(|e| failure(e.into()))?;
            return Ok(first);
        }
        replay::insert(
            &mut tx,
            cx,
            (&self.actor, &self.key, self.tool, &self.hash),
            &value,
        )
        .await
        .map_err(|e| failure(e.into()))?;
        tx.commit().await.map_err(|e| failure(e.into()))?;
        Ok(value)
    }
}

/// A stored result is re-authorized against the caller's current access before it is returned:
/// a next action whose task the caller can no longer read is dropped (ADR-0004, OR-25).
async fn reauthorized(s: &Service, cx: &Ctx, mut value: Value) -> Result<Value, ToolError> {
    let Some(task) = value["next_action"]["task_key"].as_str().map(str::to_owned) else {
        return Ok(value);
    };
    let readable = s
        .readable_task_keys(cx, std::slice::from_ref(&task))
        .await
        .map_err(failure)?;
    if !readable.contains(&task)
        && let Some(object) = value.as_object_mut()
    {
        object.remove("next_action");
    }
    Ok(value)
}

fn output(value: Value) -> ToolOutput {
    let outcome = match value["status"].as_str() {
        Some("proposed") => Outcome::Proposed,
        Some("recorded") => Outcome::Recorded,
        _ => Outcome::Applied,
    };
    ToolOutput::with_outcome(value, outcome)
}

fn meta(args: &Value, request: &Request) -> Meta {
    Meta {
        reason: text(args, "reason").map(str::to_owned),
        confidence: args["confidence"].as_f64(),
        evidence: args
            .get("evidence")
            .filter(|e| e.as_array().is_some_and(|a| !a.is_empty()))
            .cloned(),
        idempotency_key: Some(request.key.clone()),
    }
}

/// The `202` body of a write that did not apply, like REST's; `None` when it applied.
fn held(gated: &Gated) -> Option<Value> {
    let (status, key, settling) = match gated {
        Gated::Applied { .. } => return None,
        Gated::Proposed(key) => ("proposed", key, false),
        Gated::Pending(key) => ("proposed", key, true),
        Gated::Recorded(key) => ("recorded", key, false),
    };
    let mut value = json!({"status": status, "proposal": key});
    if status == "proposed" {
        value["review_url"] = json!(format!("/review/{key}"));
    }
    if settling {
        value["settling"] = json!(true);
    }
    Some(value)
}

fn applied(key: &str, version: Version) -> Value {
    json!({"status": "applied", "ref": key, "version": version})
}

/// Renders a company or deal write as the tool's `applied` result.
fn render_entity() -> replay::Render {
    Box::new(|any| {
        if let Some(c) = any.downcast_ref::<wrapt_crm_api::Company>() {
            Some(applied(&c.key, c.version))
        } else {
            any.downcast_ref::<wrapt_crm_api::Deal>()
                .map(|d| applied(&d.key, d.version))
        }
    })
}

async fn company_applied(s: &Service, cx: &Ctx, key: &str) -> Result<Value, ToolError> {
    let c = s.get_company(cx, key).await.map_err(failure)?;
    Ok(applied(&c.key, c.version))
}

async fn deal_applied(s: &Service, cx: &Ctx, key: &str) -> Result<Value, ToolError> {
    let d = s.get_deal(cx, key).await.map_err(failure)?;
    Ok(applied(&d.key, d.version))
}

fn typed<T: serde::de::DeserializeOwned>(value: Value, what: &str) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| invalid(format!("the {what} are invalid: {e}")))
}

fn copy(from: &Value, into: &mut Map<String, Value>, key: &str, as_key: &str) {
    if let Some(v) = from.get(key) {
        into.insert(as_key.to_owned(), v.clone());
    }
}

async fn upsert(s: &Service, cx: &Ctx, args: &Value, req: &Request) -> Result<Value, ToolError> {
    let meta = meta(args, req);
    // The project of a create (and of a domain lookup); a key derives its own (ADR-0112, B2).
    let s = &s.in_project(text(args, "project").map(str::to_owned));
    let mut fields = Map::new();
    for key in ["name", "website", "source", "relationship", "custom"] {
        copy(args, &mut fields, key, key);
    }
    copy(args, &mut fields, "owner", "owner_id");
    match text(args, "company") {
        Some(company) => {
            copy(args, &mut fields, "status", "status");
            if fields.is_empty() {
                return Err(invalid("give at least one field to change"));
            }
            let key = company_key(s, cx, company).await?;
            let version = expected(args);
            if is_agent(cx) {
                let gated = s
                    .propose_field(cx, &key, Value::Object(fields), version, meta, false)
                    .await
                    .map_err(failure)?;
                return match held(&gated) {
                    Some(value) => Ok(value),
                    None => company_applied(s, cx, &key).await,
                };
            }
            let patch: CompanyPatch = typed(Value::Object(fields), "company fields")?;
            req.arm(render_entity());
            let c = s
                .update_company_in(cx, &key, patch, version)
                .await
                .map_err(failure)?;
            Ok(applied(&c.key, c.version))
        }
        None => {
            if args.get("status").is_some_and(|v| !v.is_null()) {
                return Err(invalid("status can only be set on an existing company"));
            }
            if text(args, "name").is_none() {
                return Err(invalid("name is required to create a company"));
            }
            fields.retain(|_, v| !v.is_null());
            if args["create_deal"] == json!(true) {
                fields.insert("deal".into(), json!({}));
            }
            let input: CreateCompany = typed(Value::Object(fields), "company fields")?;
            if is_agent(cx) {
                let gated = s.propose_company(cx, &input, meta).await.map_err(failure)?;
                if let Some(value) = held(&gated) {
                    return Ok(value);
                }
                let Gated::Applied { created: Some(key) } = gated else {
                    return Err(super::unavailable());
                };
                return company_applied(s, cx, &key).await;
            }
            req.arm(render_entity());
            let c = s.create_company_in(cx, input).await.map_err(failure)?;
            Ok(applied(&c.key, c.version))
        }
    }
}

async fn stage_kind(s: &Service, cx: &Ctx, stage: &str) -> Result<StageKind, ToolError> {
    let pipelines = CrmService::pipelines(s, cx).await.map_err(crm_error)?;
    let stages: Vec<_> = pipelines.iter().flat_map(|p| p.stages.iter()).collect();
    stages
        .iter()
        .find(|st| st.key == stage)
        .map(|st| st.kind)
        .ok_or_else(|| {
            invalid(format!(
                "/stage: unknown stage; valid stage keys: {}",
                stages
                    .iter()
                    .map(|st| st.key.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })
}

async fn update_stage(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    req: &Request,
) -> Result<Value, ToolError> {
    let meta = meta(args, req);
    let stage = text(args, "stage").ok_or_else(|| invalid("stage is required"))?;
    let key = deal_key(
        s,
        cx,
        args.get("deal")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .as_ref(),
        args.get("company")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .as_ref(),
    )
    .await?;
    let kind = stage_kind(s, cx, stage).await?;
    let version = expected(args);
    let outcome = match kind {
        StageKind::Open => None,
        StageKind::Won => Some("won"),
        StageKind::Lost => Some("lost"),
    };
    let close = outcome.map(|o| {
        typed::<CloseDeal>(
            json!({"outcome": o, "reason": if o == "lost" { text(args, "lost_reason") } else { None }}),
            "close fields",
        )
    });
    if is_agent(cx) {
        let gated = match close {
            Some(close) => s.propose_close(cx, &key, &close?, version, meta).await,
            None => {
                s.propose_field(cx, &key, json!({"stage": stage}), version, meta, false)
                    .await
            }
        }
        .map_err(failure)?;
        return match held(&gated) {
            Some(value) => Ok(value),
            None => deal_applied(s, cx, &key).await,
        };
    }
    req.arm(render_entity());
    let deal = match close {
        Some(close) => s.close_deal_in(cx, &key, close?, version).await,
        None => {
            let current = s.get_deal(cx, &key).await.map_err(failure)?;
            if current.status.as_str() == "open" {
                let input = typed(json!({"stage": stage}), "move fields")?;
                s.move_deal_in(cx, &key, input, version).await
            } else {
                s.reopen_deal_in(
                    cx,
                    &key,
                    ReopenDeal {
                        stage: stage.to_owned(),
                    },
                    version,
                )
                .await
            }
        }
    }
    .map_err(failure)?;
    Ok(applied(&deal.key, deal.version))
}

async fn set_next_action(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    req: &Request,
) -> Result<Value, ToolError> {
    let key = deal_key(
        s,
        cx,
        args.get("deal")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .as_ref(),
        args.get("company")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .as_ref(),
    )
    .await?;
    let input: SetNextAction = typed(
        json!({
            "kind": args["kind"], "due": args["due"], "title": text(args, "title"),
            "request_id": req.task_request_id(),
        }),
        "next action fields",
    )?;
    let deal = s
        .set_next_action_in(cx, &key, input)
        .await
        .map_err(failure)?;
    let mut value = applied(&deal.key, deal.version);
    value["next_action"] = serde_json::to_value(&deal.next_action).unwrap_or(Value::Null);
    Ok(value)
}

async fn acknowledge_signal(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    _req: &Request,
) -> Result<Value, ToolError> {
    let id: uuid::Uuid = text(args, "signal_id")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| invalid("signal_id is the id of a signal"))?;
    let signal = s.acknowledge_signal_in(cx, id).await.map_err(failure)?;
    Ok(json!({
        "status": "applied", "ref": signal.company.key, "signal": signal.id,
        "acknowledged_at": signal.acknowledged_at,
    }))
}

async fn add_contact(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    req: &Request,
) -> Result<Value, ToolError> {
    let meta = meta(args, req);
    let company = company_key(s, cx, text(args, "company").unwrap_or_default()).await?;
    let person = match &args["person"] {
        Value::String(key) => json!(key.trim()),
        Value::Object(p) => {
            let mut person = Map::new();
            copy(&args["person"], &mut person, "full_name", "full_name");
            copy(&args["person"], &mut person, "phone", "phone");
            copy(&args["person"], &mut person, "linkedin_url", "linkedin_url");
            person.retain(|_, v| !v.is_null());
            let email = p.get("email").cloned().unwrap_or(Value::Null);
            person.insert("emails".into(), json!([{"email": email, "primary": true}]));
            Value::Object(person)
        }
        _ => return Err(invalid("person is a key such as P-12 or an object")),
    };
    let input: AddContact = typed(
        json!({
            "person": person, "title": text(args, "title"),
            "is_primary_contact": args["primary"] == json!(true),
        }),
        "contact fields",
    )?;
    let person_key = if is_agent(cx) {
        let gated = s
            .propose_contact(cx, &company, &input, meta)
            .await
            .map_err(failure)?;
        if let Some(value) = held(&gated) {
            return Ok(value);
        }
        match (&input.person, gated) {
            (wrapt_crm_api::PersonRef::Existing(key), _) => key.clone(),
            (_, Gated::Applied { created: Some(key) }) => key,
            _ => return Err(super::unavailable()),
        }
    } else {
        let company_ref = company.clone();
        req.arm(Box::new(move |any| {
            any.downcast_ref::<wrapt_crm_api::Contact>()
                .map(|c| json!({"status": "applied", "ref": c.person.key, "company": company_ref}))
        }));
        s.add_contact_in(cx, &company, input)
            .await
            .map_err(failure)?
            .person
            .key
    };
    Ok(json!({"status": "applied", "ref": person_key, "company": company}))
}

async fn propose_field(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    req: &Request,
) -> Result<Value, ToolError> {
    let meta = meta(args, req);
    let target = text(args, "target").ok_or_else(|| invalid("target is required"))?;
    let known = [
        wrapt_crm_api::COMPANY,
        wrapt_crm_api::DEAL,
        wrapt_crm_api::PERSON,
    ]
    .into_iter()
    .any(|prefix| repo::parse_key(prefix, target).is_some());
    if !known {
        return Err(invalid("/target: use a key such as C-12, D-40 or P-7"));
    }
    let field = text(args, "field").ok_or_else(|| invalid("field is required"))?;
    let changes = json!({ field: args["value"] });
    let gated = s
        .propose_field(cx, target, changes, expected(args), meta, true)
        .await
        .map_err(failure)?;
    if let Some(value) = held(&gated) {
        return Ok(value);
    }
    if repo::parse_key(wrapt_crm_api::DEAL, target).is_some() {
        deal_applied(s, cx, target).await
    } else if repo::parse_key(wrapt_crm_api::COMPANY, target).is_some() {
        company_applied(s, cx, target).await
    } else {
        Ok(json!({"status": "applied", "ref": target}))
    }
}

async fn propose_merge(
    s: &Service,
    cx: &Ctx,
    args: &Value,
    req: &Request,
) -> Result<Value, ToolError> {
    let meta = meta(args, req);
    let from = text(args, "from").ok_or_else(|| invalid("from is required"))?;
    let into = text(args, "into").ok_or_else(|| invalid("into is required"))?;
    let reason = text(args, "reason").ok_or_else(|| invalid("reason is required"))?;
    let entity = if repo::parse_key(wrapt_crm_api::COMPANY, from).is_some() {
        MergeEntity::Company
    } else if repo::parse_key(wrapt_crm_api::PERSON, from).is_some() {
        MergeEntity::Person
    } else {
        return Err(invalid(
            "/from: use a company or person key such as C-12 or P-7",
        ));
    };
    let kind = match entity {
        MergeEntity::Company => wrapt_crm_api::COMPANY,
        MergeEntity::Person => wrapt_crm_api::PERSON,
    };
    if repo::parse_key(kind, into).is_none() {
        return Err(invalid("/into: the survivor must be the same kind as from"));
    }
    let payload = MergePayload {
        entity,
        into: into.to_owned(),
        fields: typed(args["fields"].clone(), "merge fields")?,
        deal_survivors: typed(args["deal_survivors"].clone(), "deal survivors")?,
        reason: Some(reason.to_owned()),
        evidence: None,
    };
    if entity == MergeEntity::Person && payload.deal_survivors.is_some() {
        return Err(invalid("/deal_survivors: only companies have deals"));
    }
    let gated = s
        .propose_merge(cx, from, &payload, meta)
        .await
        .map_err(failure)?;
    held(&gated).ok_or_else(super::unavailable)
}

pub(super) async fn run(s: &Service, tool: Tool, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let cx = &call.cx;
    let args = &call.args;
    s.enabled(cx).map_err(crm_error)?;
    let req = Request::new(cx, tool.name(), args)?;
    if text(args, "reason").is_some_and(|r| r.chars().count() > 2000)
        || args
            .get("confidence")
            .and_then(Value::as_f64)
            .is_some_and(|v| !(0.0..=1.0).contains(&v))
    {
        return Err(invalid(
            "reason or confidence is outside its allowed bounds",
        ));
    }
    if let Some(first) = req.replay(s, cx).await? {
        return Ok(output(reauthorized(s, cx, first).await?));
    }
    let enlist = req.enlist.clone();
    let done = replay::ENLIST
        .scope(enlist, async {
            match tool {
                Tool::Upsert => upsert(s, cx, args, &req).await,
                Tool::UpdateStage => update_stage(s, cx, args, &req).await,
                Tool::SetNextAction => set_next_action(s, cx, args, &req).await,
                Tool::AddContact => add_contact(s, cx, args, &req).await,
                Tool::AcknowledgeSignal => acknowledge_signal(s, cx, args, &req).await,
                Tool::ProposeField => propose_field(s, cx, args, &req).await,
                Tool::ProposeMerge => propose_merge(s, cx, args, &req).await,
                Tool::Search | Tool::GetCompany | Tool::Timeline => {
                    Err(ToolError::new(ErrorCode::Internal, "internal error"))
                }
            }
        })
        .await;
    let value = match done {
        Ok(value) => value,
        // An identical request that overlapped this one may have recorded its result first, so
        // this write aborted without changing anything; its result is the answer.
        Err(error) => {
            return match req.replay(s, cx).await {
                Ok(Some(first)) => Ok(output(reauthorized(s, cx, first).await?)),
                Err(other) => Err(other),
                Ok(None) => Err(error),
            };
        }
    };
    if req.enlist.recorded() {
        return Ok(output(value));
    }
    Ok(output(req.record(s, cx, value).await?))
}
