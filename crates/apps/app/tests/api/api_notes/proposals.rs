//! Held-back note edits through the assembled app (plan D13, D14, WK2a H3): an agent's edit that
//! the page's policy holds back becomes a proposal in the review queue, a person's approval applies
//! it exactly once through the registered `notes.edit` handler, and the review API shows its diff
//! and reverts it. Agent callers are fixed principals behind the app's real layer stack and
//! routes (agent tokens belong to the sandbox listener, which has no REST API).
//!
//! The generic gate cannot be talked around: an agent with a `direct` grant that submits or gates
//! a `notes.edit` gets a pending proposal on a `review` page and a refusal on a `read_only` page.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Authorization, Credentials,
};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_http::{HttpApp, HttpContext, layers};
use wrapt_notes::{FilesEraseError, FilesEraser, LateEditHandler, NotesDeps};
use wrapt_shell::{ShellDeps, ShellRegistry};

use crate::api_notes::client::{Api, Browser, Reply, show};
use crate::support::{TOM, send};

const NOTE: &str = "/api/v1/notes/{key}";
const CONTENT: &str = "/api/v1/notes/{key}/content";
const EDIT: &str = "/api/v1/notes/{key}:edit";
const PROPOSALS: &str = "/api/v1/review/proposals";
const PROPOSAL: &str = "/api/v1/review/proposals/{key}";
const DECIDE: &str = "/api/v1/review/proposals/{key}:";

/// Maps bearer tokens to fixed agent callers.
struct Tokens(HashMap<String, Authenticated>);

impl Authenticator for Tokens {
    fn authenticate<'a>(&'a self, credentials: &'a Credentials) -> AuthFuture<'a> {
        let result = match &credentials.authorization {
            Some(Authorization::Bearer(token)) => {
                self.0.get(token).cloned().ok_or(AuthError::Unauthenticated)
            }
            _ => Err(AuthError::Unauthenticated),
        };
        Box::pin(async move { result })
    }
}

/// The replay guard of these agent callers: the production guard belongs to the app's own
/// router, so this one lets a replay through when the stored answer declared its resources (the
/// layer has matched the access fingerprint already).
struct Replays;

impl wrapt_http::idempotency::ReplayGuard for Replays {
    fn may_replay<'a>(
        &'a self,
        _current: &'a wrapt_core::auth::Authenticated,
        stored: &'a wrapt_http::idempotency::StoredOutcome,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, wrapt_http::ApiError>> + Send + 'a>,
    > {
        let declared = !stored.resource_ids.is_empty();
        Box::pin(async move { Ok(declared) })
    }
}

struct NoEraser;

impl FilesEraser for NoEraser {
    fn erase_owners<'a>(
        &'a self,
        _owner_ids: &'a [Uuid],
    ) -> BoxFuture<'a, Result<wrapt_notes::FilesErasure, FilesEraseError>> {
        Box::pin(async { Ok(wrapt_notes::FilesErasure::default()) })
    }
}

fn agent_info(source: &str) -> AgentInfo {
    AgentInfo {
        kind: AgentKind::Thread,
        reference: source.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude_code".to_owned(),
    }
}

/// An agent of `user` as run `source` whose write policy is `mode`.
fn agent(user: UserId, source: &str, mode: PolicyMode, ids: Vec<Uuid>) -> (Actor, Principal) {
    let info = agent_info(source);
    let mut principal = Principal::new(user, Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, mode)),
    );
    principal.principal_ids = ids;
    principal.scopes = Some(
        ["notes:read", "notes:write", "review:read", "review:write"]
            .iter()
            .map(|scope| scope.parse().unwrap())
            .collect(),
    );
    (
        Actor::Agent {
            user_id: user,
            agent: info,
        },
        principal,
    )
}

fn authenticated(principal: &Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal.clone()),
        credential_id: Uuid::now_v7(),
        access_fingerprint: "fp-fictional".to_owned(),
        csrf_token: None,
    }
}

pub(crate) const DIRECT: &str = "agent-direct";
const REVIEW: &str = "agent-review";

pub(crate) struct World {
    pub(crate) api: Api,
    stop: CancellationToken,
    agents: HttpApp,
    direct_cx: Ctx,
    pub(crate) space: String,
    /// A restricted space (Tom administers, Ann views) made before the agents'
    /// principals were built, so the agents can write in it; empty unless asked for.
    pub(crate) team: String,
}

impl World {
    pub(crate) async fn new() -> Self {
        Self::build(false).await
    }

    /// As [`World::new`] with the restricted space `team`.
    pub(crate) async fn with_team() -> Self {
        Self::build(true).await
    }

    async fn build(with_team: bool) -> Self {
        let api = Api::new().await;
        let mut team = String::new();
        if with_team {
            let made = api.create(&api.tom, "Team", "restricted").await;
            assert_eq!(made.status, 201, "{}", show(&made));
            team = made.body["id"].as_str().unwrap().to_owned();
            let ann = api
                .add_member(&api.tom, &team, crate::api_notes::client::ANN, "viewer")
                .await;
            assert_eq!(ann.status, 201, "{}", show(&ann));
        }
        let (_http, tasks) = crate::support::http_app_with_extensions(&api.t);
        let stop = CancellationToken::new();
        tokio::spawn(wrapt_app::supervise::supervise(
            stop.clone(),
            Duration::from_secs(5),
            tasks,
        ));
        let ids = api.principal_ids(&api.tom).await;
        let (_, direct) = agent(TOM, "TH-1", PolicyMode::Direct, ids.clone());
        let (_, review) = agent(TOM, "TH-2", PolicyMode::Review, ids.clone());
        let tokens = Tokens(HashMap::from([
            (DIRECT.to_owned(), authenticated(&direct)),
            (REVIEW.to_owned(), authenticated(&review)),
        ]));
        let readiness = wrapt_app::http::Readiness::new();
        readiness.set_ready();
        let parts = wrapt_app::http::api_router(&api.t.app, &readiness)
            .split()
            .unwrap();
        let platform = &api.t.app.platform;
        let context = HttpContext::new(
            platform.http.clone(),
            Arc::new(tokens),
            platform.clock.clone(),
        )
        .with_idempotency(platform.db.clone(), Some(Arc::new(Replays)));
        let agents = layers::apply(parts.router, &parts.routes, Arc::new(context));

        let (actor, principal) = agent(TOM, "TH-1", PolicyMode::Direct, ids);
        let direct_cx = Ctx::builder(actor, principal, platform.clock.clone())
            .build()
            .unwrap();
        let space = api.space("Product").await;
        let world = Self {
            api,
            stop,
            agents,
            direct_cx,
            space,
            team,
        };
        world.wait_for_the_leader().await;
        world
    }

    /// Edits go through the collaboration leader, which is elected a moment after start.
    async fn wait_for_the_leader(&self) {
        let page = self
            .api
            .new_page(&self.api.tom, &self.space, "Warm-up", "text")
            .await;
        let key = page.body["key"].as_str().unwrap().to_owned();
        for _ in 0..80 {
            let reply = self
                .person_edit(&key, json!([{"op": "append", "markdown": "ready"}]))
                .await;
            if reply.status != 503 {
                assert_eq!(reply.status, 200, "{}", show(&reply));
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        panic!("no leader was elected");
    }

    pub(crate) async fn person_edit(&self, key: &str, ops: Value) -> Reply {
        self.api
            .call(
                &self.api.tom,
                "POST",
                EDIT,
                &format!("/api/v1/notes/{key}:edit"),
                &[("idempotency-key", &Uuid::now_v7().to_string())],
                Some(json!({"ops": ops})),
            )
            .await
    }

    /// A page of the space whose agent policy is `policy` (`None`: inherited).
    pub(crate) async fn page(&self, policy: Option<&str>, markdown: &str) -> String {
        self.page_in(&self.space, policy, markdown).await
    }

    /// As [`World::page`] in `space`; the space's administrator sets the policy.
    pub(crate) async fn page_in(
        &self,
        space: &str,
        policy: Option<&str>,
        markdown: &str,
    ) -> String {
        let page = self
            .api
            .new_page(&self.api.tom, space, "Plan", markdown)
            .await;
        let key = page.body["key"].as_str().unwrap().to_owned();
        if let Some(policy) = policy {
            let patched = self
                .api
                .call(
                    if space == self.team {
                        &self.api.tom
                    } else {
                        &self.api.maya
                    },
                    "PATCH",
                    NOTE,
                    &format!("/api/v1/notes/{key}"),
                    &[],
                    Some(json!({
                        "agent_policy": policy,
                        "expected_version": page.body["version"],
                    })),
                )
                .await;
            assert_eq!(patched.status, 200, "{}", show(&patched));
        }
        key
    }

    pub(crate) async fn body(&self, key: &str) -> String {
        let reply = self
            .api
            .call(
                &self.api.tom,
                "GET",
                CONTENT,
                &format!("/api/v1/notes/{key}/content"),
                &[],
                None,
            )
            .await;
        assert_eq!(reply.status, 200, "{}", show(&reply));
        reply.body["body"].as_str().unwrap().to_owned()
    }

    /// A request as the agent behind `token`.
    pub(crate) async fn as_agent(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        self.as_agent_keyed(token, method, uri, body, &Uuid::now_v7().to_string())
            .await
    }

    async fn as_agent_keyed(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
        idem: &str,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header("idempotency-key", idem);
        let request = match body {
            Some(json) => {
                let bytes = serde_json::to_vec(&json).unwrap();
                builder = builder
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::CONTENT_LENGTH, bytes.len());
                builder.body(Body::from(bytes)).unwrap()
            }
            None => builder.body(Body::empty()).unwrap(),
        };
        let response = send(&self.agents, request, None).await;
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Reply {
            status,
            headers,
            body,
        }
    }

    /// As [`World::agent_edit`] with the caller's own `Idempotency-Key`.
    pub(crate) async fn agent_edit_keyed(
        &self,
        token: &str,
        key: &str,
        body: Value,
        idem: &str,
    ) -> Reply {
        self.as_agent_keyed(
            token,
            "POST",
            &format!("/api/v1/notes/{key}:edit"),
            Some(body),
            idem,
        )
        .await
    }

    pub(crate) async fn agent_edit(&self, token: &str, key: &str, body: Value) -> Reply {
        self.as_agent(
            token,
            "POST",
            &format!("/api/v1/notes/{key}:edit"),
            Some(body),
        )
        .await
    }

    /// `POST /api/v1/review/proposals` of a `notes.edit`.
    pub(crate) async fn submit(&self, token: &str, key: &str, ops: Value, idem: &str) -> Reply {
        self.as_agent(
            token,
            "POST",
            PROPOSALS,
            Some(json!({
                "kind": "notes.edit",
                "target_ref": key,
                "payload": {"ops": ops, "base_version": null, "reason": "tidy"},
                "idempotency_key": idem,
            })),
        )
        .await
    }

    /// A `ProposalDraft` (as JSON: the type belongs to the shell's API crate).
    fn draft(&self, key: &str, ops: &Value, idem: &str) -> Value {
        json!({
            "kind": "notes.edit",
            "target_ref": key,
            "payload": {"ops": ops, "base_version": null, "reason": "tidy"},
            "rationale_md": null,
            "confidence": null,
            "source_ref": null,
            "idempotency_key": idem,
            "acl": null,
        })
    }

    /// The proposal as `who` reads it, with its version tag.
    pub(crate) async fn proposal(&self, who: &Browser, key: &str) -> Reply {
        self.api
            .call(
                who,
                "GET",
                PROPOSAL,
                &format!("{PROPOSALS}/{key}"),
                &[],
                None,
            )
            .await
    }

    pub(crate) async fn decide(&self, who: &Browser, key: &str, action: &str) -> Reply {
        let current = self.proposal(who, key).await;
        assert_eq!(current.status, 200, "{}", show(&current));
        let tag = current.header("etag").to_owned();
        self.api
            .call(
                who,
                "POST",
                &format!("{DECIDE}{action}"),
                &format!("{PROPOSALS}/{key}:{action}"),
                &[
                    ("if-match", tag.as_str()),
                    ("idempotency-key", &Uuid::now_v7().to_string()),
                ],
                Some(json!({})),
            )
            .await
    }

    async fn rows(&self, sql: &'static str) -> Vec<Value> {
        let rows: Vec<(Value,)> = sqlx::query_as(sql)
            .fetch_all(self.api.t.test.admin())
            .await
            .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }

    pub(crate) async fn agent_edits(&self) -> Vec<Value> {
        self.rows("SELECT to_jsonb(e) FROM notes.agent_edit e ORDER BY created_at, id")
            .await
    }

    async fn edited_events(&self) -> Vec<Value> {
        self.rows(
            "SELECT to_jsonb(o) FROM events.outbox o WHERE o.type = 'notes.note.edited'
             ORDER BY o.occurred_at, o.id",
        )
        .await
    }
}

impl Drop for World {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// The dependencies of a proposal service over the app's database whose registry holds the real
/// handler: `wrapt_shell::proposal_service(shell_deps(&api))` calls `submit` and `gate`
/// directly (the app does not depend on the shell's API crate, so the service stays unnamed).
fn shell_deps(api: &Api) -> ShellDeps {
    let p = &api.t.app.platform;
    let late = LateEditHandler::new();
    late.set_deps(NotesDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        people: Arc::new(p.identity.clone()),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        authenticator: Arc::new(p.identity.clone()),
        recheck: p.user_recheck.clone(),
        realtime: wrapt_realtime::RealtimeConfig::default(),
        files_eraser: Arc::new(NoEraser),
        jobs: p.late_jobs.clone(),
        gate: wrapt_notes::LateGate::new(),
        directory: Arc::new(p.projects.clone()),
        probe: Arc::new(wrapt_plugins_api::AlwaysOn),
    });
    let registry = wrapt_shell::register_shell_types(ShellRegistry::builder())
        .apply_handler(wrapt_notes::edit_handler(late))
        .build()
        .unwrap();
    ShellDeps {
        review: Default::default(),
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        clock: p.clock.clone(),
        registry: Arc::new(registry),
        jobs: p.late_jobs.clone(),
        mail: p.mail.weak_sender(),
        app_origin: p.http.app_origin.clone(),
        integrations: Arc::new(p.integrations.clone()),
        zone_cache: p.zone_cache.clone(),
        projects: Arc::new(p.projects.clone()),
        modules: Arc::new(wrapt_plugins_api::AlwaysOn),
        setup: Arc::default(),
        step_source: Arc::new(wrapt_shell::NoSteps),
    }
}

pub(crate) fn replace(old: &str, new: &str) -> Value {
    json!([{"op": "str_replace", "old": old, "new": new}])
}

// ------------------------------------------------------------------------ generic submission

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_direct_grant_cannot_submit_or_gate_an_edit_around_the_pages_policy() {
    let w = World::new().await;
    let review = w.page(Some("review"), "# Plan\n\nalpha\n\nbeta").await;
    let read_only = w.page(Some("read_only"), "# Plan\n\nalpha\n\nbeta").await;

    // REST: a pending proposal on a review page, a refusal on a read-only page.
    let pending = w
        .submit(DIRECT, &review, replace("alpha", "gamma"), "s-1")
        .await;
    assert_eq!(pending.status, 201, "{}", show(&pending));
    assert_eq!(pending.body["state"], "pending", "{}", show(&pending));
    assert_eq!(pending.body["kind"], "notes.edit");
    let refused = w
        .submit(DIRECT, &read_only, replace("alpha", "gamma"), "s-2")
        .await;
    assert_eq!(refused.status, 403, "{}", show(&refused));

    // The service, directly: `submit` stores a pending proposal, `gate` proposes, and on a
    // read-only page both are refused.
    let service = wrapt_shell::proposal_service(shell_deps(&w.api));
    let draft = |key: &str, new: &str, idem: &str| {
        serde_json::from_value(w.draft(key, &replace("alpha", new), idem)).unwrap()
    };
    let submitted = service
        .submit(&w.direct_cx, draft(&review, "delta", "s-3"))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(submitted.proposal.state).unwrap(),
        "pending"
    );
    let gated = service
        .gate(&w.direct_cx, draft(&review, "omega", "s-4"))
        .await
        .unwrap();
    assert!(format!("{gated:?}").starts_with("Proposed("), "{gated:?}");
    let submit_refused = service
        .submit(&w.direct_cx, draft(&read_only, "x", "s-5"))
        .await
        .unwrap_err();
    assert_eq!(format!("{submit_refused:?}"), "Forbidden");
    let gate_refused = service
        .gate(&w.direct_cx, draft(&read_only, "x", "s-6"))
        .await
        .unwrap();
    assert_eq!(format!("{gate_refused:?}"), "Denied");

    // Nothing was applied anywhere.
    assert!(w.body(&review).await.contains("alpha"));
    assert!(w.body(&read_only).await.contains("alpha"));
    assert!(w.agent_edits().await.is_empty());
}

// ------------------------------------------------------------------------ end to end

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_on_a_review_page_waits_and_one_approval_applies_it_exactly_once() {
    let w = World::new().await;
    let key = w.page(Some("review"), "# Plan\n\nalpha\n\nbeta").await;

    let proposed = w
        .agent_edit(
            DIRECT,
            &key,
            json!({"ops": replace("alpha", "gamma"), "reason": "tidy"}),
        )
        .await;
    assert_eq!(proposed.status, 202, "{}", show(&proposed));
    assert_eq!(proposed.body["status"], "proposed");
    let pc = proposed.body["proposal"].as_str().unwrap().to_owned();
    assert!(pc.starts_with("PC-"), "{pc}");
    assert!(w.body(&key).await.contains("alpha"), "nothing applied yet");
    assert!(w.agent_edits().await.is_empty());

    // The review queue shows the change as long text.
    let shown = w.proposal(&w.api.tom, &pc).await;
    assert_eq!(shown.status, 200, "{}", show(&shown));
    assert_eq!(shown.body["state"], "pending");
    assert_eq!(shown.body["diff"]["class"], "long_text", "{}", show(&shown));
    assert_eq!(shown.body["diff"]["field"], "body");
    assert!(
        shown.body["diff"]["before_md"]
            .as_str()
            .unwrap()
            .contains("alpha")
    );
    assert!(
        shown.body["diff"]["after_md"]
            .as_str()
            .unwrap()
            .contains("gamma")
    );

    let approved = w.decide(&w.api.tom, &pc, "approve").await;
    assert_eq!(approved.status, 200, "{}", show(&approved));
    assert_eq!(approved.body["state"], "applied", "{}", show(&approved));
    let body = w.body(&key).await;
    assert!(body.contains("gamma") && !body.contains("alpha"), "{body}");

    // Exactly once: one record naming the proposal, one edited event by the approver with the
    // agent among its authors.
    let records = w.agent_edits().await;
    assert_eq!(records.len(), 1);
    assert!(records[0]["proposal_id"].is_string());
    assert_eq!(records[0]["source_ref"], "TH-1");
    let events: Vec<Value> = w
        .edited_events()
        .await
        .into_iter()
        .filter(|e| e["payload"]["agent_edit_id"].is_string())
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["actor"]["type"], "user");
    assert_eq!(events[0]["actor"]["user_id"], json!(TOM.as_uuid()));
    assert!(
        events[0]["payload"]["authors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["agent"] == "TH-1")
    );
    // A second approval is refused and changes nothing.
    let again = w.decide(&w.api.tom, &pc, "approve").await;
    assert!(
        again.status == 409 || again.status == 422,
        "{}",
        show(&again)
    );
    assert_eq!(w.agent_edits().await.len(), 1);
    assert_eq!(w.body(&key).await.matches("gamma").count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn propose_mode_on_a_direct_page_also_creates_a_proposal() {
    let w = World::new().await;
    let key = w.page(Some("direct"), "# Plan\n\nalpha\n\nbeta").await;
    let proposed = w
        .agent_edit(
            DIRECT,
            &key,
            json!({"ops": replace("beta", "delta"), "mode": "propose"}),
        )
        .await;
    assert_eq!(proposed.status, 202, "{}", show(&proposed));
    assert_eq!(proposed.body["status"], "proposed");
    assert!(w.body(&key).await.contains("beta"));
    // Without `mode: propose` the same agent edits a direct page at once.
    let direct = w
        .agent_edit(DIRECT, &key, json!({"ops": replace("alpha", "omega")}))
        .await;
    assert_eq!(direct.status, 200, "{}", show(&direct));
    assert_eq!(direct.body["status"], "applied");
    // An agent whose own policy is review is held back even on a direct page.
    let held = w
        .agent_edit(REVIEW, &key, json!({"ops": replace("omega", "sigma")}))
        .await;
    assert_eq!(held.status, 202, "{}", show(&held));
    // A read-only page refuses agents altogether.
    let locked = w.page(Some("read_only"), "# Plan\n\nalpha").await;
    let refused = w
        .agent_edit(DIRECT, &locked, json!({"ops": replace("alpha", "x")}))
        .await;
    assert_eq!(refused.status, 403, "{}", show(&refused));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_is_a_stale_409_when_the_anchor_was_removed_since() {
    let w = World::new().await;
    let key = w.page(Some("review"), "# Plan\n\nalpha\n\nbeta").await;
    let proposed = w
        .agent_edit(DIRECT, &key, json!({"ops": replace("alpha", "gamma")}))
        .await;
    assert_eq!(proposed.status, 202, "{}", show(&proposed));
    let pc = proposed.body["proposal"].as_str().unwrap().to_owned();

    // A person rewrites the very text the proposal anchors on.
    let moved = w.person_edit(&key, replace("alpha", "omega")).await;
    assert_eq!(moved.status, 200, "{}", show(&moved));

    let stale = w.decide(&w.api.tom, &pc, "approve").await;
    assert_eq!(
        (stale.status, stale.code()),
        (409, "proposal_stale"),
        "{}",
        show(&stale)
    );
    let body = w.body(&key).await;
    assert!(body.contains("omega") && !body.contains("gamma"), "{body}");
    assert!(w.agent_edits().await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_review_api_reverts_an_applied_edit_unless_its_blocks_changed_since() {
    let w = World::new().await;
    let key = w.page(Some("review"), "# Plan\n\nalpha\n\nbeta").await;

    // Reverts cleanly.
    let first = w
        .agent_edit(DIRECT, &key, json!({"ops": replace("alpha", "gamma")}))
        .await;
    let pc = first.body["proposal"].as_str().unwrap().to_owned();
    assert_eq!(w.decide(&w.api.tom, &pc, "approve").await.status, 200);
    assert!(w.body(&key).await.contains("gamma"));
    let reverted = w.decide(&w.api.tom, &pc, "revert").await;
    assert_eq!(reverted.status, 200, "{}", show(&reverted));
    let body = w.body(&key).await;
    assert!(body.contains("alpha") && !body.contains("gamma"), "{body}");
    let records = w.agent_edits().await;
    assert!(records[0]["reverted_at"].is_string());

    // A block people changed since is a conflict and stays as it is.
    let second = w
        .agent_edit(DIRECT, &key, json!({"ops": replace("beta", "delta")}))
        .await;
    let pc2 = second.body["proposal"].as_str().unwrap().to_owned();
    assert_eq!(w.decide(&w.api.tom, &pc2, "approve").await.status, 200);
    let changed = w.person_edit(&key, replace("delta", "epsilon")).await;
    assert_eq!(changed.status, 200, "{}", show(&changed));
    let conflict = w.decide(&w.api.tom, &pc2, "revert").await;
    assert_eq!(
        (conflict.status, conflict.code()),
        (409, "revert_conflict"),
        "{}",
        show(&conflict)
    );
    assert!(w.body(&key).await.contains("epsilon"));
}
