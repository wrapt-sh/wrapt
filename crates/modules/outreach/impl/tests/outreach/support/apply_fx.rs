//! The `outreach.send` handler over real tables and fake neighbours: a scripted Gmail boundary
//! that keeps receipts, one Google connection per person, and sources that are always readable.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::id::UserId;
use wrapt_core::principal::AgentScope;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::{Ctx, Timestamp};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_integrations_api::sdk::ActionReceipt;
use wrapt_integrations_api::{
    ActionReceiptRecord, ActionReceipts, CatalogEntry, ConnectRequest, Connection, ConnectionEmail,
    ConnectionId, EmailState, GoogleMail, IntegrationsError, IntegrationsService, MailSendError,
    OutboundEmail, PersonRef, ReconnectRequest, ScopeKind, Status, receipt_key,
};
use wrapt_outreach::{LateOutreach, OutreachDeps};
use wrapt_outreach_api::{SourceAccess, SourceError, SourceInfo, SourceRef};
use wrapt_shell_api::{
    ApplyHandler, Attempt, GateOutcome, Proposal, ProposalClass, ProposalDraft, ProposalId,
    ProposalService, ProposalState, ProposalView, ShellError, Submitted, Target,
};

use super::{Fx, user};

/// What the next Gmail call does.
#[derive(Debug, Clone)]
pub enum Mode {
    /// Accepts, stores the receipt and answers.
    Ok,
    /// Refuses with this error before anything is sent.
    Fail(MailSendError),
    /// Accepts the message, then the answer is lost: no receipt, `OutcomeUnknown`.
    LostAfterSend,
    /// Accepts the message (and stores its receipt when `receipt`), signals [`FakeMail::entered`]
    /// and waits for [`FakeMail::proceed`] before answering: the send is inside the provider call.
    Block { receipt: bool },
}

/// The Gmail boundary and the receipts it keeps.
#[derive(Default)]
pub struct FakeMail {
    script: Mutex<VecDeque<Mode>>,
    /// Every call, as `(user, key, mail)`.
    pub calls: Mutex<Vec<(Uuid, String, OutboundEmail)>>,
    /// The messages Gmail took.
    pub delivered: Mutex<Vec<OutboundEmail>>,
    receipts: Mutex<HashMap<String, ActionReceiptRecord>>,
    connections: Mutex<HashMap<Uuid, Uuid>>,
    /// Signalled when a [`Mode::Block`] call has accepted the message.
    pub entered: tokio::sync::Notify,
    /// A [`Mode::Block`] call waits for this before it answers.
    pub proceed: tokio::sync::Notify,
}

impl FakeMail {
    pub fn script(&self, modes: impl IntoIterator<Item = Mode>) {
        self.script.lock().unwrap().extend(modes);
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn delivered_count(&self) -> usize {
        self.delivered.lock().unwrap().len()
    }

    pub fn last_call(&self) -> OutboundEmail {
        self.calls.lock().unwrap().last().unwrap().2.clone()
    }

    fn connection_of(&self, user: Uuid) -> Uuid {
        *self
            .connections
            .lock()
            .unwrap()
            .entry(user)
            .or_insert_with(Uuid::now_v7)
    }

    /// The receipt of the message sent under `key` by `user`'s connection, as the boundary stores
    /// it, when a message was accepted.
    pub fn store_receipt(&self, user: Uuid, key: &str, at: Timestamp) {
        let connection = self.connection_of(user);
        let stored = receipt_key(ConnectionId::from_uuid(connection), key);
        self.receipts.lock().unwrap().insert(
            stored.clone(),
            ActionReceiptRecord {
                id: Uuid::now_v7(),
                connection_id: ConnectionId::from_uuid(connection),
                kind: "email".into(),
                provider: "google".into(),
                idempotency_key: stored,
                external_id: Some("gm-recovered".into()),
                thread_id: Some("th-recovered".into()),
                status: "executed".into(),
                created_at: at,
            },
        );
    }
}

#[async_trait]
impl GoogleMail for FakeMail {
    async fn send(
        &self,
        cx: &Ctx,
        user_id: Uuid,
        email: OutboundEmail,
        idempotency_key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        self.calls
            .lock()
            .unwrap()
            .push((user_id, idempotency_key.to_owned(), email.clone()));
        let mode = self.script.lock().unwrap().pop_front().unwrap_or(Mode::Ok);
        match mode {
            Mode::Fail(error) => Err(error),
            Mode::LostAfterSend => {
                self.delivered.lock().unwrap().push(email);
                Err(MailSendError::OutcomeUnknown)
            }
            Mode::Block { receipt } => {
                self.delivered.lock().unwrap().push(email);
                if receipt {
                    self.store_receipt(user_id, idempotency_key, cx.now());
                }
                self.entered.notify_one();
                self.proceed.notified().await;
                Ok(ActionReceipt {
                    external_id: Some("gm-blocked".into()),
                    detail: json!({"thread_id": "th-1"}),
                })
            }
            Mode::Ok => {
                self.delivered.lock().unwrap().push(email);
                self.store_receipt(user_id, idempotency_key, cx.now());
                Ok(ActionReceipt {
                    external_id: Some(format!("gm-{}", self.delivered_count())),
                    detail: json!({"thread_id": "th-1"}),
                })
            }
        }
    }
}

#[async_trait]
impl ActionReceipts for FakeMail {
    async fn action_receipt(
        &self,
        _cx: &Ctx,
        idempotency_key: &str,
    ) -> Result<Option<ActionReceiptRecord>, IntegrationsError> {
        Ok(self.receipts.lock().unwrap().get(idempotency_key).cloned())
    }
}

/// One Google connection per person, with the email state the test sets.
pub struct FakeConnections {
    mail: Arc<FakeMail>,
    states: Mutex<HashMap<Uuid, EmailState>>,
}

impl FakeConnections {
    pub fn set(&self, user: UserId, state: Option<EmailState>) {
        let mut states = self.states.lock().unwrap();
        match state {
            Some(state) => states.insert(user.as_uuid(), state),
            None => states.remove(&user.as_uuid()),
        };
    }
}

#[async_trait]
impl IntegrationsService for FakeConnections {
    async fn catalog(&self, _: &Ctx) -> Result<Vec<CatalogEntry>, IntegrationsError> {
        Ok(Vec::new())
    }

    async fn list_connections(&self, cx: &Ctx) -> Result<Vec<Connection>, IntegrationsError> {
        let me = cx.principal().user_id;
        let Some(state) = self.states.lock().unwrap().get(&me.as_uuid()).copied() else {
            return Ok(Vec::new());
        };
        let now = cx.now();
        Ok(vec![Connection {
            id: ConnectionId::from_uuid(self.mail.connection_of(me.as_uuid())),
            provider: "google".into(),
            provider_name: "Google".into(),
            scope_kind: ScopeKind::User,
            owner: Some(PersonRef {
                id: me,
                name: "Fictional person".into(),
            }),
            external_account_id: "110".into(),
            display_name: format!("person{}@mail.example", me.as_uuid().as_u128() & 0xff),
            granted_scopes: Vec::new(),
            status: Status::Active,
            status_detail: None,
            last_error: None,
            streams: Vec::new(),
            webhook_path: None,
            config: serde_json::Map::new(),
            configured_by_environment: false,
            email: Some(ConnectionEmail { state }),
            created_at: now,
            updated_at: now,
        }])
    }

    async fn connect(&self, _: &Ctx, _: ConnectRequest) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }

    async fn reconnect(
        &self,
        _: &Ctx,
        _: ConnectionId,
        _: ReconnectRequest,
    ) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }

    async fn disconnect(&self, _: &Ctx, _: ConnectionId) -> Result<Connection, IntegrationsError> {
        Err(IntegrationsError::Forbidden)
    }
}

/// Sources that are readable unless a test says otherwise.
#[derive(Default)]
pub struct Sources {
    answers: Mutex<HashMap<String, Result<SourceInfo, SourceError>>>,
}

impl Sources {
    /// Makes the source `reference` answer `answer`.
    pub fn set(&self, reference: &str, answer: Result<SourceInfo, SourceError>) {
        self.answers
            .lock()
            .unwrap()
            .insert(reference.to_owned(), answer);
    }
}

#[async_trait]
impl SourceAccess for Sources {
    async fn check(&self, _: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError> {
        self.answers
            .lock()
            .unwrap()
            .get(&source.reference)
            .cloned()
            .unwrap_or_else(|| Ok(SourceInfo::default()))
    }
}

/// The review queue's `submit`: one proposal per idempotency key, and a script of failures.
#[derive(Default)]
pub struct FakeGate {
    /// Every submitted draft that was accepted, once per key.
    pub filed: Mutex<Vec<ProposalDraft>>,
    /// Every `submit` call, accepted or not.
    pub calls: Mutex<Vec<ProposalDraft>>,
    keys: Mutex<HashMap<String, String>>,
    fail: Mutex<VecDeque<ShellError>>,
}

impl FakeGate {
    /// The next `submit` fails with `error`.
    pub fn fail_next(&self, error: ShellError) {
        self.fail.lock().unwrap().push_back(error);
    }

    pub fn filed(&self) -> Vec<ProposalDraft> {
        self.filed.lock().unwrap().clone()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

fn fake_proposal(key: &str, draft: &ProposalDraft) -> Proposal {
    let at: Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
    Proposal {
        id: ProposalId::new(),
        key: key.parse().unwrap(),
        reference: key.parse().unwrap(),
        kind: draft.kind.clone(),
        class: ProposalClass::OutboundAction,
        state: ProposalState::Pending,
        target_ref: draft.target_ref.clone(),
        base_version: None,
        stale_at: None,
        rationale_md: None,
        sources: None,
        confidence: None,
        redacted: false,
        source_ref: String::new(),
        proposer: Actor::User { user_id: user(1) },
        created_by: user(1),
        reviewers: Vec::new(),
        decided_by: None,
        decision: None,
        policy_outcome: None,
        applied: None,
        error: None,
        op: None,
        test: false,
        expires_at: at,
        version: wrapt_core::Version::INITIAL,
        created_at: at,
        updated_at: at,
        diff: None,
        transitions: None,
        project_id: None,
    }
}

#[async_trait]
impl ProposalService for FakeGate {
    async fn submit(&self, _cx: &Ctx, draft: ProposalDraft) -> Result<Submitted, ShellError> {
        self.calls.lock().unwrap().push(draft.clone());
        if let Some(error) = self.fail.lock().unwrap().pop_front() {
            return Err(error);
        }
        let mut keys = self.keys.lock().unwrap();
        let (key, replayed) = match keys.get(&draft.idempotency_key) {
            Some(key) => (key.clone(), true),
            None => {
                let mut filed = self.filed.lock().unwrap();
                filed.push(draft.clone());
                let key = format!("PC-{}", filed.len());
                keys.insert(draft.idempotency_key.clone(), key.clone());
                (key, false)
            }
        };
        Ok(Submitted {
            proposal: fake_proposal(&key, &draft),
            replayed,
        })
    }

    async fn gate(&self, _cx: &Ctx, _draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        Err(ShellError::Internal("gate is not used for drafts".into()))
    }

    async fn get(
        &self,
        _cx: &Ctx,
        _key: &wrapt_core::refs::HumanKey,
    ) -> Result<Proposal, ShellError> {
        Err(ShellError::NotFound)
    }
}

/// The handler over a database.
pub struct ApplyFx {
    pub fx: Fx,
    pub mail: Arc<FakeMail>,
    pub connections: Arc<FakeConnections>,
    pub sources: Arc<Sources>,
    pub gate: Arc<FakeGate>,
    pub deps: OutreachDeps,
    pub handler: Arc<dyn ApplyHandler>,
}

pub fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}

impl ApplyFx {
    pub async fn new() -> Self {
        let fx = Fx::new().await;
        let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
        config.workspace_domains = vec!["wrapt.example".to_owned()];
        let identity = Identity::new(
            IdentityDeps {
                db: fx.test.db().clone(),
                clock: fx.clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            config,
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let emails: Vec<String> = (1..=4).map(|n| format!("user{n}@wrapt.example")).collect();
        let handles: Vec<String> = (1..=4).map(|n| format!("@user{n}")).collect();
        let seeds: Vec<_> = (1..=4)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: "Fictional person",
                // Person 4 is the administrator.
                role: if n == 4 { Role::Admin } else { Role::Member },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let mail = Arc::new(FakeMail::default());
        let connections = Arc::new(FakeConnections {
            mail: mail.clone(),
            states: Mutex::new(HashMap::new()),
        });
        let sources = Arc::new(Sources::default());
        let gate = Arc::new(FakeGate::default());
        let deps = OutreachDeps {
            db: fx.test.db().clone(),
            graph: fx.graph.clone(),
            events: fx.events.clone(),
            identity,
            settings: fx.settings.clone(),
            jobs: wrapt_jobs::LateJobs::new(),
            clock: fx.clock.clone(),
            sources: sources.clone(),
            mail: mail.clone(),
            receipts: mail.clone(),
            connections: connections.clone(),
            gate: wrapt_outreach::Late::new(),
            projects: None,
        };
        deps.gate.set(gate.clone());
        let late = LateOutreach::new();
        late.set(deps.clone());
        let handler = wrapt_outreach::apply_handlers(&late).remove(0);
        Self {
            fx,
            mail,
            connections,
            sources,
            gate,
            deps,
            handler,
        }
    }

    /// Mail's own database handle gets a pool of one connection, as with
    /// `[db.plugin_pools.mail] max_connections = 1`; the other modules keep the test pool. The
    /// handler is rebuilt over it.
    pub async fn with_a_pool_of_one_connection(self) -> Self {
        self.with_a_pool_of(1, 500).await
    }

    /// Mail's own database handle gets a pool of `max` connections that waits `acquire_ms` for one.
    pub async fn with_a_pool_of(mut self, max: u32, acquire_ms: u64) -> Self {
        let cfg: wrapt_db::DbConfig = serde_json::from_value(json!({
            "url": "unused", "max_connections": max, "acquire_timeout_ms": acquire_ms
        }))
        .unwrap();
        self.deps.db = wrapt_db::Db::connect_with(
            self.fx.test.connect_options(),
            &cfg,
            wrapt_db::ProcessKind::Server,
        )
        .await
        .unwrap();
        let late = LateOutreach::new();
        late.set(self.deps.clone());
        self.handler = wrapt_outreach::apply_handlers(&late).remove(0);
        self
    }

    /// A session of person `n`.
    pub fn cx(&self, n: u128) -> Ctx {
        Ctx::builder(
            Actor::User { user_id: user(n) },
            // Person 4 is the administrator of the identity seed below.
            if n == 4 {
                Principal::new(user(n), Role::Admin, PrincipalKind::Session)
            } else {
                member(n)
            },
            self.fx.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// A thread (`TH-<thread>`) acting for person `n`.
    pub fn agent_cx(&self, n: u128, thread: u32) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: format!("TH-{thread}").parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let principal = Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(
            AgentScope::new(
                info.grant_id,
                info.reference.clone(),
                "2030-01-01T00:00:00Z".parse().unwrap(),
            ),
        );
        Ctx::builder(
            Actor::Agent {
                user_id: user(n),
                agent: info,
            },
            principal,
            self.fx.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// A personal access token of person `n`.
    pub fn token_cx(&self, n: u128) -> Ctx {
        let p = Principal::new(user(n), Role::Member, PrincipalKind::Pat);
        Ctx::builder(Actor::User { user_id: user(n) }, p, self.fx.clock.clone())
            .build()
            .unwrap()
    }

    pub fn system(&self) -> Ctx {
        Ctx::system("outreach.tests", self.fx.clock.clone())
    }

    /// An open draft for person `n` with a proposal view for it.
    pub async fn proposal(&self, n: u128) -> Prop {
        let (draft, draft_key) = wrapt_outreach::testkit::drafts::seed(
            self.fx.test.db(),
            &self.fx.graph,
            &self.system(),
            &wrapt_outreach::testkit::drafts::Seed {
                on_behalf_of: user(n).as_uuid(),
                to: &["ana@acme.example"],
                subject: "Hello from the example team",
                body: "Hi Ana, a short note.",
                readers: &[],
            },
        )
        .await
        .unwrap();
        let id = ProposalId::from_uuid(Uuid::now_v7());
        let key: HumanKey = "PC-1".parse().unwrap();
        wrapt_outreach::testkit::drafts::set_proposal(
            self.fx.test.db(),
            &self.system(),
            draft,
            "PC-1",
        )
        .await
        .unwrap();
        let view = ProposalView {
            id,
            key,
            kind: "outreach.send".into(),
            class: ProposalClass::OutboundAction,
            state: ProposalState::Approved,
            target: Some(Target {
                reference: draft_key.parse::<Ref>().unwrap(),
                id: draft,
            }),
            base_version: None,
            payload: json!({
                "to": ["ana@acme.example"],
                "cc": [],
                "subject": "Hello from the example team",
                "text": "Hi Ana, a short note.",
                "source_ref": null,
                "subject_refs": [],
                "on_behalf_of": user(n).as_uuid(),
            }),
            edits: None,
            validated: None,
            applied: None,
            proposer: Actor::User { user_id: user(n) },
            created_by: user(n),
        };
        Prop { view, draft }
    }

    /// `(status, body_md)` of a draft.
    pub async fn draft(&self, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, body_md FROM outreach.draft WHERE id = $1")
            .bind(id)
            .fetch_one(self.fx.test.admin())
            .await
            .unwrap()
    }

    /// `(status, error_code, body_md)` of the claim of a proposal, if any.
    pub async fn claim(
        &self,
        proposal: ProposalId,
    ) -> Option<(String, Option<String>, Option<String>)> {
        sqlx::query_as(
            "SELECT status, error_code, body_md FROM outreach.send_request WHERE idempotency_key = $1",
        )
        .bind(format!("proposal:{}", proposal.as_uuid()))
        .fetch_optional(self.fx.test.admin())
        .await
        .unwrap()
    }

    /// Makes the claim look as old as a crashed server would leave it.
    pub async fn age_claim(&self, proposal: ProposalId, secs: i64) {
        sqlx::query(
            "UPDATE outreach.send_request SET created_at = created_at - make_interval(secs => $2) \
             WHERE idempotency_key = $1",
        )
        .bind(format!("proposal:{}", proposal.as_uuid()))
        .bind(secs as f64)
        .execute(self.fx.test.admin())
        .await
        .unwrap();
    }

    pub async fn ledger(&self, proposal: ProposalId) -> Option<(i64, Option<Value>)> {
        sqlx::query_as(
            "SELECT fenced_through, result FROM outreach.apply_ledger WHERE proposal_id = $1 AND operation = 'apply'",
        )
        .bind(proposal.as_uuid())
        .fetch_optional(self.fx.test.admin())
        .await
        .unwrap()
    }

    pub async fn attempt(
        &self,
        view: &ProposalView,
        n: u64,
    ) -> Result<wrapt_shell_api::Applied, wrapt_shell_api::ApplyError> {
        self.handler
            .apply(
                &self.cx(1),
                &wrapt_shell_api::ApplyCall {
                    view,
                    edits: view.edits.as_ref(),
                    attempt: Attempt(n),
                },
            )
            .await
    }
}

/// A proposal view and the draft it targets.
pub struct Prop {
    pub view: ProposalView,
    pub draft: Uuid,
}
