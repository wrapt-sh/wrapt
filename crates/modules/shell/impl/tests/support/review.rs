//! Proposal fixture world, shared with the apply/recovery builders.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use super::{Entity, Fx, fixture_registry, user};
use async_trait::async_trait;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::ops::Deref;
use std::sync::{Arc, Mutex};
use uuid::Uuid;
use wrapt_authz::{Action, Resource, Visibility, require};
use wrapt_core::principal::DataClass;
use wrapt_core::refs::Prefix;
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_db::{Schema, Tx};
use wrapt_graph::{
    Acl, EntityMetaPatch, Graph, GraphRegistry, ModuleGraph, NewEntity, OutboxSink, PrefixSpec,
};
use wrapt_jobs::{Jobs, QueueSpec};
use wrapt_shell::{LateDeps, register_shell_types};
use wrapt_shell_api::*;

pub const SCHEMA: Schema = Schema::new("fx_widgets");
pub const FIELD: &str = "crm.fixture_field";
pub const TEXT: &str = "crm.fixture_text";
pub const CREATE: &str = "crm.fixture_create";
pub const POST: &str = "crm.fixture_post";

const FX: PrefixSpec = PrefixSpec {
    prefix: Prefix::new("FX"),
    module: "crm",
    entity_type: "fixture",
    children: &[],
    autodetect: true,
    route: "/fixtures/{key}",
    previous_owner: None,
};
pub struct ReviewFx {
    pub fx: Fx,
    pub handler: Arc<FixtureHandler>,
    pub create_handler: Arc<FixtureHandler>,
    /// The `outbound_action` handler (`POST`).
    pub post_handler: Arc<FixtureHandler>,
}
impl Deref for ReviewFx {
    type Target = Fx;
    fn deref(&self) -> &Fx {
        &self.fx
    }
}
impl ReviewFx {
    pub async fn new() -> Self {
        Self::build(None).await
    }
    pub async fn publishing(publisher: Arc<dyn wrapt_shell::Publisher>) -> Self {
        Self::build(Some(publisher)).await
    }
    async fn build(publisher: Option<Arc<dyn wrapt_shell::Publisher>>) -> Self {
        let mut fx = match publisher.clone() {
            Some(publisher) => Fx::comments_publishing(publisher).await,
            None => Fx::comments().await,
        };
        // Every consumer uses the review world's final deps, including its graph and handler
        // registry, rather than the original comments world's already-filled late cell.
        let late = LateDeps::new();
        let mut events = wrapt_events::Events::builder();
        for module in wrapt_shell::module_events()
            .into_iter()
            .chain(super::fixture_events())
            .chain([wrapt_graph::events::module_events()])
        {
            events = events.module(module);
        }
        for consumer in wrapt_shell::inbox_consumers(late.clone(), &fx.deps.registry) {
            events = events.consumer(consumer);
        }
        events = events
            .consumer(wrapt_shell::comments_merged_consumer(late.clone()))
            .consumer(wrapt_shell::review_acl_consumer(late.clone()))
            .consumer(match publisher {
                Some(publisher) => wrapt_shell::notify_consumer_with(late.clone(), publisher),
                None => wrapt_shell::notify_consumer(late.clone()),
            });
        fx.deps.events = events.build().unwrap();
        sqlx::raw_sql("CREATE SEQUENCE graph.key_seq_fx; ALTER SEQUENCE graph.key_seq_fx OWNER TO harness_migrator; GRANT USAGE ON SEQUENCE graph.key_seq_fx TO harness_fx_widgets; CREATE TABLE fx_widgets.review_target (id uuid PRIMARY KEY, version bigint NOT NULL, fields jsonb NOT NULL); CREATE TABLE fx_widgets.review_ledger (proposal_id uuid, operation text, fenced_through bigint NOT NULL DEFAULT 0, result jsonb, PRIMARY KEY (proposal_id, operation)); CREATE TABLE fx_widgets.review_effect (proposal_id uuid NOT NULL, attempt bigint NOT NULL); GRANT SELECT, INSERT, UPDATE, DELETE ON fx_widgets.review_target, fx_widgets.review_ledger, fx_widgets.review_effect TO harness_fx_widgets")
            .execute(fx.test.admin()).await.unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_shell::module_graph())
                .module(ModuleGraph {
                    schema: SCHEMA,
                    module: "crm",
                    prefixes: &[FX],
                    namespaces: &[],
                    link_kinds: &[],
                })
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(fx.deps.events.clone())),
        );
        graph
            .sync_registry(&fx.deps.db, &fx.system_ctx())
            .await
            .unwrap();
        let handler = Arc::new(FixtureHandler::new(
            FIELD,
            ProposalClass::EntityPatch,
            fx.deps.db.clone(),
            graph.clone(),
        ));
        let mut builder = register_shell_types(fixture_registry().builder)
            .apply_handler(handler.clone())
            .comment_policy(
                wrapt_core::refs::Prefix::new("FX"),
                Arc::new(FixtureCommentPolicy(handler.controls.clone())),
            );
        let create_handler = Arc::new(FixtureHandler::new(
            CREATE,
            ProposalClass::EntityCreate,
            fx.deps.db.clone(),
            graph.clone(),
        ));
        builder = builder.apply_handler(create_handler.clone());
        let post_handler = Arc::new(FixtureHandler::new(
            POST,
            ProposalClass::OutboundAction,
            fx.deps.db.clone(),
            graph.clone(),
        ));
        builder = builder.apply_handler(post_handler.clone());
        builder = builder.apply_handler(Arc::new(FixtureHandler::new(
            TEXT,
            ProposalClass::LongText,
            fx.deps.db.clone(),
            graph.clone(),
        )));
        fx.deps.graph = graph;
        fx.deps.registry = Arc::new(builder.build().unwrap());
        fx.deps.review = wrapt_shell::ReviewConfig {
            lease: std::time::Duration::from_secs(2),
            ..Default::default()
        };
        assert!(late.set(fx.deps.clone()));
        let (spec, expire_handler) = wrapt_shell::expire_job(late.clone());
        let (reconcile, reconcile_handler) = wrapt_shell::reconcile_job(late.clone());
        let (unsnooze, unsnooze_handler) = wrapt_shell::unsnooze_job(late.clone());
        fx.jobs = Jobs::builder(fx.clock.clone())
            .queue(QueueSpec::new("maintenance", 1))
            .job_kind(spec, expire_handler)
            .job_kind(reconcile, reconcile_handler)
            .job_kind(unsnooze, unsnooze_handler)
            .schedule(wrapt_shell::expire_schedule())
            .build()
            .unwrap();
        fx.jobs
            .sync(&fx.deps.db, &fx.system_ctx(), wrapt_jobs::Generation(1))
            .await
            .unwrap();
        fx.late = late;
        Self {
            fx,
            handler,
            create_handler,
            post_handler,
        }
    }
    /// A project in the directory and in the registry's table (graph rows reference it).
    pub async fn add_project(&self, slug: &str, name: &str) -> Uuid {
        let id = self.projects.add(slug, name);
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(slug)
            .bind(name)
            .execute(self.test.admin())
            .await
            .unwrap();
        id
    }
    pub fn service(&self) -> Arc<dyn ProposalService> {
        wrapt_shell::proposal_service(self.deps.clone())
    }
    pub fn api(&self) -> super::http::Api {
        super::http::Api::new(self.deps.clone(), self.clock.clone())
    }
    pub async fn target(&self, fields: Value) -> Entity {
        self.target_acl(fields, Acl::org()).await
    }
    pub async fn target_acl(&self, fields: Value, acl: Acl) -> Entity {
        self.target_in(fields, acl, None).await
    }
    /// A target registered in `project` (`None` leaves the graph row without one).
    pub async fn target_in_project(&self, fields: Value, project: Option<Uuid>) -> Entity {
        self.target_in(fields, Acl::org(), project).await
    }
    /// Moves the target to `project`.
    pub async fn move_target(&self, target: &Entity, project: Uuid) {
        sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
            .bind(target.id)
            .bind(project)
            .execute(self.test.admin())
            .await
            .unwrap();
    }
    async fn target_in(&self, fields: Value, acl: Acl, project: Option<Uuid>) -> Entity {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        let id = Uuid::now_v7();
        let registered = self
            .deps
            .graph
            .register_entity_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: Prefix::new("FX"),
                    title: "Fixture target".into(),
                    chip_state: None,
                    acl,
                },
                project,
            )
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO fx_widgets.review_target (id, version, fields) VALUES ($1, 1, $2)",
        )
        .bind(id)
        .bind(fields)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        Entity {
            id,
            reference: registered.to_string().parse().unwrap(),
        }
    }
    pub async fn edit_target(&self, target: &Entity, fields: Value) {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        sqlx::query("UPDATE fx_widgets.review_target SET version = version + 1, fields = fields || $2 WHERE id = $1").bind(target.id).bind(fields).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    pub async fn restrict_target(&self, target: &Entity, ns: &[u128]) {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        self.deps
            .graph
            .update_entity(
                &mut tx,
                target.id,
                EntityMetaPatch {
                    acl: Some(Acl {
                        visibility: Visibility::Restricted,
                        principals: ns.iter().map(|n| user(*n).as_uuid()).collect(),
                        data_class: None,
                    }),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    pub async fn remove_target(&self, target: &Entity) {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        self.deps.graph.delete(&mut tx, target.id).await.unwrap();
        tx.commit().await.unwrap();
    }
    pub async fn merge_target(&self, loser: &Entity, winner: &Entity) {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        self.deps
            .graph
            .merge(&mut tx, loser.id, winner.id)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    pub async fn effects(&self, id: ProposalId) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM fx_widgets.review_effect WHERE proposal_id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
    pub async fn stored(&self, id: ProposalId) -> Value {
        sqlx::query_scalar("SELECT to_jsonb(p) FROM shell.proposal p WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
    pub fn elapse_lease(&self) {
        self.clock.advance(jiff::SignedDuration::from_secs(3));
    }
    pub async fn run_review_job(&self, kind: &str) {
        let mut tx = Tx::begin(&self.deps.db, wrapt_shell::SCHEMA, &self.system_ctx())
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &self.jobs,
            &self.deps.db,
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
    }
    pub async fn reconcile(&self) {
        self.run_review_job("review.reconcile").await;
    }
    pub async fn deactivate(&self, n: u128) {
        sqlx::query("UPDATE identity.\"user\" SET status='suspended' WHERE id=$1")
            .bind(user(n).as_uuid())
            .execute(self.test.admin())
            .await
            .unwrap();
    }
    /// Poll through the selected crash barrier, then drop the request with timeout.
    pub async fn drop_decision(
        &self,
        api: &super::http::Api,
        p: &Proposal,
        action: &str,
        token: &str,
        version: i64,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(5),async {
            let key=p.key.to_string();
            let call=api.decide_proposal(token,&key,action,json!({}),Some(version));
            tokio::pin!(call);
            tokio::select! { r=&mut call => panic!("expected interrupted {action}: {:?}",r.body), ()=self.handler.controls.entered.notified()=>{} }
            assert!(tokio::time::timeout(std::time::Duration::from_millis(1),&mut call).await.is_err());
        }).await.expect("request did not reach crash barrier");
    }
}

pub fn draft(target: Option<&Entity>, idem: &str, field: &str, after: Value) -> ProposalDraft {
    let mut payload = json!({"changes":[{"field":field,"before":"claimed"}]});
    payload["changes"][0]["after"] = after;
    ProposalDraft {
        kind: FIELD.into(),
        target_ref: target.map(|t| t.reference.clone()),
        payload,
        rationale_md: None,
        sources: vec![],
        confidence: None,
        source_ref: None,
        reviewers: vec![],
        idempotency_key: idem.into(),
        test: false,
        acl: None,
        review_required: false,
        project: None,
    }
}

#[derive(Default)]
pub struct Controls {
    pub authoritative_acl: Mutex<Option<ProposalAcl>>,
    /// The registered comment policy refuses every comment while set.
    pub comment_refused: std::sync::atomic::AtomicBool,
    /// The people the registered comment policy wants told of a new root comment.
    pub comment_recipients: Mutex<Vec<wrapt_core::id::UserId>>,
    pub policy_floor: Mutex<Option<PolicyFloor>>,
    pub validation_error: Mutex<Option<ApplyError>>,
    pub apply_error: Mutex<Option<ApplyError>>,
    pub revert_error: Mutex<Option<ApplyError>>,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
    pub calls: Mutex<VecDeque<CallMode>>,
    pub seen_scopes: Mutex<Vec<Option<Vec<String>>>>,
    pub settle_error: Mutex<Option<String>>,
    pub settled: tokio::sync::Notify,
    /// `validate_approval` refuses once with this error.
    pub approval_refusal: Mutex<Option<ApplyError>>,
    /// How many times `validate_approval` ran.
    pub approval_checks: std::sync::atomic::AtomicUsize,
    /// The handler declares `editable()` while set.
    pub editable: std::sync::atomic::AtomicBool,
    /// `settle` answers `Uncertain` instead of fencing while set.
    pub settle_uncertain: std::sync::atomic::AtomicBool,
    /// The edits each `apply` saw.
    pub seen_edits: Mutex<Vec<Option<Value>>>,
    /// The project the handler declares as its creation's destination (`destination_project`).
    pub destination: Mutex<Option<Uuid>>,
}

/// Explicit barriers make recovery tests independent of scheduling or wall-clock sleeps.
#[derive(Default)]
pub struct Barrier {
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}
impl Barrier {
    pub async fn wait(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(5), self.entered.notified())
            .await
            .expect("fixture did not reach barrier");
    }
    async fn hold(&self) {
        self.entered.notify_one();
        self.release.notified().await;
    }
}
#[derive(Clone, Default)]
pub enum CallMode {
    #[default]
    Normal,
    CrashBeforeCommit,
    CrashAfterCommit,
    UnknownAfterCommit,
    UnknownNoEffect,
    BeforeBegin(Arc<Barrier>),
    AtCommit(Arc<Barrier>),
    AfterCommit(Arc<Barrier>),
}
pub struct FixtureCommentPolicy(pub Arc<Controls>);
#[async_trait]
impl CommentPolicy for FixtureCommentPolicy {
    async fn may_comment(&self, _: &Ctx, _: &Target) -> Result<bool, ShellError> {
        Ok(!self
            .0
            .comment_refused
            .load(std::sync::atomic::Ordering::SeqCst))
    }

    async fn recipients_of_new_comment(
        &self,
        _: &Ctx,
        _: &Target,
    ) -> Result<Vec<wrapt_core::id::UserId>, ShellError> {
        Ok(self.0.comment_recipients.lock().unwrap().clone())
    }
}

pub struct FixtureHandler {
    pub kind: &'static str,
    pub class: ProposalClass,
    pub db: wrapt_db::Db,
    pub graph: Graph,
    pub controls: Arc<Controls>,
}
impl FixtureHandler {
    pub fn new(kind: &'static str, class: ProposalClass, db: wrapt_db::Db, graph: Graph) -> Self {
        Self {
            kind,
            class,
            db,
            graph,
            controls: Arc::new(Controls::default()),
        }
    }
    pub fn refuse_validation(&self, error: ApplyError) {
        *self.controls.validation_error.lock().unwrap() = Some(error);
    }
    pub fn calls(&self, calls: impl IntoIterator<Item = CallMode>) {
        self.controls.calls.lock().unwrap().extend(calls);
    }
    fn changes(p: &ProposalView) -> Result<Map<String, Value>, ApplyError> {
        match p.class {
            ProposalClass::EntityPatch => p.payload["changes"]
                .as_array()
                .ok_or_else(bad)?
                .iter()
                .map(|c| {
                    Ok((
                        c["field"].as_str().ok_or_else(bad)?.to_owned(),
                        c["after"].clone(),
                    ))
                })
                .collect(),
            ProposalClass::EntityCreate => p.payload["fields"].as_object().cloned().ok_or_else(bad),
            ProposalClass::LongText => Ok(Map::from_iter([(
                p.payload["field"].as_str().unwrap_or("body").to_owned(),
                p.payload["after_md"].clone(),
            )])),
            ProposalClass::OutboundAction => {
                Ok(Map::from_iter([("text".into(), p.payload["text"].clone())]))
            }
        }
    }
    async fn values(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        p: &ProposalView,
        fields: &Map<String, Value>,
        lock: bool,
    ) -> Result<(Option<Version>, Map<String, Value>), ApplyError> {
        let (version, current, acl, module, id) = if let Some(target) = &p.target {
            let mut qb = sqlx::QueryBuilder::new(
                "SELECT t.version, t.fields FROM fx_widgets.review_target t WHERE t.id = ",
            );
            qb.push_bind(target.id).push(" AND ");
            wrapt_graph::sql::push_readable(&mut qb, cx.principal(), "t.id").map_err(unknown)?;
            if lock {
                qb.push(" FOR UPDATE OF t");
            }
            let (version, current): (Version, Value) = qb
                .build_query_as()
                .fetch_optional(&mut **tx)
                .await
                .map_err(unknown)?
                .ok_or(ApplyError::Refused {
                    code: ErrorCode::NotFound,
                    message: "target unavailable".into(),
                })?;
            let acl = self
                .graph
                .entity_acl(tx, cx.principal(), &[target.id])
                .await
                .map_err(unknown)?
                .remove(&target.id)
                .ok_or_else(bad)?;
            (
                Some(version),
                current.as_object().cloned().unwrap_or_default(),
                acl.acl,
                acl.module,
                target.id,
            )
        } else {
            (None, Map::new(), Acl::org(), "crm".into(), Uuid::nil())
        };
        require(
            cx.principal(),
            Action::Write,
            &Resource {
                id,
                module: &module,
                visibility: acl.visibility,
                acl_principals: &acl.principals,
                data_class: acl.data_class,
            },
        )
        .map_err(|_| ApplyError::Refused {
            code: ErrorCode::Forbidden,
            message: "target is not writable".into(),
        })?;
        for field in fields.keys() {
            require(
                cx.principal(),
                Action::Write,
                &Resource {
                    id,
                    module: &module,
                    visibility: acl.visibility,
                    acl_principals: &acl.principals,
                    data_class: if field == "email" {
                        Some(DataClass::CrmPii)
                    } else {
                        acl.data_class
                    },
                },
            )
            .map_err(|_| ApplyError::Refused {
                code: ErrorCode::Forbidden,
                message: "field is not writable".into(),
            })?;
        }
        let readable = fields
            .keys()
            .filter(|f| {
                f.as_str() != "email"
                    || wrapt_authz::effective_classes(cx.principal()).contains(DataClass::CrmPii)
            })
            .map(|f| (f.clone(), current.get(f).cloned().unwrap_or(Value::Null)))
            .collect();
        Ok((version, readable))
    }
    async fn ledger(
        &self,
        tx: &mut Tx,
        id: ProposalId,
        op: Operation,
    ) -> Result<(i64, Option<Value>), ApplyError> {
        sqlx::query("INSERT INTO fx_widgets.review_ledger (proposal_id, operation) VALUES ($1, $2) ON CONFLICT DO NOTHING").bind(id.as_uuid()).bind(op.as_str()).execute(&mut **tx).await.map_err(unknown)?;
        sqlx::query_as("SELECT fenced_through, result FROM fx_widgets.review_ledger WHERE proposal_id = $1 AND operation = $2 FOR UPDATE").bind(id.as_uuid()).bind(op.as_str()).fetch_one(&mut **tx).await.map_err(unknown)
    }
    async fn record(
        &self,
        mut tx: Tx,
        id: ProposalId,
        op: Operation,
        result: &Settled,
        mode: &CallMode,
    ) -> Result<(), ApplyError> {
        sqlx::query("UPDATE fx_widgets.review_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2").bind(id.as_uuid()).bind(op.as_str()).bind(serde_json::to_value(result).map_err(unknown)?).execute(&mut *tx).await.map_err(unknown)?;
        if matches!(mode, CallMode::CrashBeforeCommit) {
            self.controls.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if let CallMode::AtCommit(barrier) = mode {
            barrier.hold().await;
        }
        tx.commit().await.map_err(unknown)?;
        if let CallMode::AfterCommit(barrier) = mode {
            barrier.hold().await;
        }
        if matches!(mode, CallMode::CrashAfterCommit) {
            self.controls.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if matches!(mode, CallMode::UnknownAfterCommit) {
            return Err(unknown("lost revert commit acknowledgement"));
        }
        Ok(())
    }
}
fn bad() -> ApplyError {
    ApplyError::Refused {
        code: ErrorCode::ValidationFailed,
        message: "invalid fixture change".into(),
    }
}
fn unknown(e: impl std::fmt::Display) -> ApplyError {
    ApplyError::Unknown(e.to_string())
}

#[async_trait]
impl ApplyHandler for FixtureHandler {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn class(&self) -> ProposalClass {
        self.class
    }
    fn editable(&self) -> bool {
        self.controls
            .editable
            .load(std::sync::atomic::Ordering::SeqCst)
    }
    async fn destination_project(
        &self,
        _: &Ctx,
        _: &ProposalView,
    ) -> Result<Option<Uuid>, ApplyError> {
        Ok(*self.controls.destination.lock().unwrap())
    }
    async fn validate_approval(&self, _: &Ctx, _: &ProposalView) -> Result<(), ApplyError> {
        self.controls
            .approval_checks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        match self.controls.approval_refusal.lock().unwrap().take() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
    async fn validate(
        &self,
        cx: &Ctx,
        p: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let fields = Self::changes(p)?;
        if let Some(edits) = edits {
            let allowed = match p.class {
                ProposalClass::EntityPatch | ProposalClass::LongText => edits
                    .as_object()
                    .is_some_and(|e| e.keys().all(|f| fields.contains_key(f))),
                ProposalClass::OutboundAction => self.editable() && edits.is_object(),
                ProposalClass::EntityCreate => false,
            };
            if !allowed {
                return Err(bad());
            }
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unknown)?;
        let (version, current) = self.values(&mut tx, cx, p, &fields, false).await?;
        if let Some(error) = self.controls.validation_error.lock().unwrap().take() {
            return Err(error);
        }
        let expected = p
            .base_version
            .map(Version::get)
            .or_else(|| p.payload["base_version"].as_i64());
        if expected.is_some() && version.map(Version::get) != expected {
            return Err(ApplyError::Stale {
                current: json!({"version":version,"fields":current}),
            });
        }
        tx.rollback().await.map_err(unknown)?;
        Ok(Validated {
            version,
            fields: fields.keys().cloned().collect(),
            field_classes: if fields.contains_key("email") {
                vec![DataClass::CrmPii]
            } else {
                vec![]
            },
            current,
            policy_floor: *self.controls.policy_floor.lock().unwrap(),
            acl: self.controls.authoritative_acl.lock().unwrap().clone(),
        })
    }
    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let p = call.view;
        let mode = self
            .controls
            .calls
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        self.controls.seen_scopes.lock().unwrap().push(
            cx.principal()
                .scopes
                .as_ref()
                .map(|s| s.iter().map(ToString::to_string).collect()),
        );
        if let CallMode::BeforeBegin(barrier) = &mode {
            barrier.hold().await;
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unknown)?;
        let (fence, result) = self.ledger(&mut tx, p.id, Operation::Apply).await?;
        if let Some(result) = result {
            if let Settled::Applied(result) = serde_json::from_value(result).map_err(unknown)? {
                return Ok(result);
            }
            return Err(bad());
        }
        if fence >= i64::try_from(call.attempt.0).map_err(unknown)? {
            return Err(ApplyError::Fenced);
        }
        if matches!(mode, CallMode::UnknownNoEffect) {
            return Err(unknown("uncertain before effect"));
        }
        if let Some(error) = self.controls.apply_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut fields = Self::changes(p)?;
        self.controls
            .seen_edits
            .lock()
            .unwrap()
            .push(call.edits.or(p.edits.as_ref()).cloned());
        if let Some(edits) = call.edits.or(p.edits.as_ref()) {
            let edits = edits.as_object().ok_or_else(bad)?;
            if p.class == ProposalClass::OutboundAction && self.editable() {
                // The edit shape is the handler's; the fixture has no draft row to change.
            } else if !matches!(
                p.class,
                ProposalClass::EntityPatch | ProposalClass::LongText
            ) || edits.keys().any(|f| !fields.contains_key(f))
            {
                return Err(bad());
            } else {
                fields.extend(edits.clone());
            }
        }
        let (version, inverse) = self.values(&mut tx, cx, p, &fields, true).await?;
        if version != p.base_version {
            return Err(ApplyError::Stale {
                current: json!({"version":version,"fields":inverse}),
            });
        }
        let (version, created_ref, created_id) = if let Some(target) = &p.target {
            let version: Version = sqlx::query_scalar("UPDATE fx_widgets.review_target SET fields = fields || $2, version = version + 1 WHERE id = $1 RETURNING version").bind(target.id).bind(json!(fields)).fetch_one(&mut *tx).await.map_err(unknown)?;
            (Some(version), None, None)
        } else {
            let id = Uuid::now_v7();
            let entity = self
                .graph
                .register_entity(
                    &mut tx,
                    NewEntity {
                        id,
                        prefix: Prefix::new("FX"),
                        title: "Fixture creation".into(),
                        chip_state: None,
                        acl: Acl::org(),
                    },
                )
                .await
                .map_err(unknown)?;
            sqlx::query(
                "INSERT INTO fx_widgets.review_target (id, version, fields) VALUES ($1, 1, $2)",
            )
            .bind(id)
            .bind(json!(fields))
            .execute(&mut *tx)
            .await
            .map_err(unknown)?;
            (
                Some(Version::INITIAL),
                Some(entity.to_string().parse().unwrap()),
                Some(id),
            )
        };
        let result = Applied {
            version,
            created_ref,
            created_id,
            at: cx.now(),
            inverse: json!(inverse),
        };
        sqlx::query("INSERT INTO fx_widgets.review_effect (proposal_id,attempt) VALUES ($1,$2)")
            .bind(p.id.as_uuid())
            .bind(i64::try_from(call.attempt.0).map_err(unknown)?)
            .execute(&mut *tx)
            .await
            .map_err(unknown)?;
        sqlx::query("UPDATE fx_widgets.review_ledger SET result=$2 WHERE proposal_id=$1 AND operation='apply'").bind(p.id.as_uuid()).bind(serde_json::to_value(Settled::Applied(result.clone())).map_err(unknown)?).execute(&mut *tx).await.map_err(unknown)?;
        if matches!(mode, CallMode::CrashBeforeCommit) {
            self.controls.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if let CallMode::AtCommit(barrier) = &mode {
            barrier.hold().await;
        }
        tx.commit().await.map_err(unknown)?;
        if let CallMode::AfterCommit(barrier) = &mode {
            barrier.hold().await;
        }
        if matches!(mode, CallMode::CrashAfterCommit) {
            self.controls.entered.notify_one();
            std::future::pending::<()>().await;
        }
        if matches!(mode, CallMode::UnknownAfterCommit) {
            return Err(unknown("lost commit acknowledgement"));
        }
        Ok(result)
    }
    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let p = call.view;
        let mode = self
            .controls
            .calls
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        self.controls.seen_scopes.lock().unwrap().push(
            cx.principal()
                .scopes
                .as_ref()
                .map(|s| s.iter().map(ToString::to_string).collect()),
        );
        if let CallMode::BeforeBegin(barrier) = &mode {
            barrier.hold().await;
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unknown)?;
        let (fence, result) = self.ledger(&mut tx, p.id, Operation::Revert).await?;
        if let Some(result) = result {
            if let Settled::Reverted(result) = serde_json::from_value(result).map_err(unknown)? {
                return Ok(result);
            }
            return Err(bad());
        }
        if fence >= i64::try_from(call.attempt.0).map_err(unknown)? {
            return Err(ApplyError::Fenced);
        }
        if matches!(mode, CallMode::UnknownNoEffect) {
            return Err(unknown("uncertain before revert effect"));
        }
        if let Some(error) = self.controls.revert_error.lock().unwrap().take() {
            return Err(error);
        }
        if self.class == ProposalClass::OutboundAction {
            return Err(ApplyError::Unsupported);
        }
        let fields = call.applied.inverse.as_object().ok_or_else(bad)?;
        // Every inverse field is authorized, including classified fields absent from a diff.
        let (version, current) = self.values(&mut tx, cx, p, fields, true).await?;
        if version != call.applied.version {
            return Err(ApplyError::Conflict {
                current: json!({"version":version,"fields":current}),
            });
        }
        let target = p.target.as_ref().ok_or_else(bad)?;
        let version = if self.class == ProposalClass::EntityCreate {
            self.graph
                .delete(&mut tx, target.id)
                .await
                .map_err(unknown)?;
            version
        } else {
            Some(sqlx::query_scalar("UPDATE fx_widgets.review_target SET fields = fields || $2, version = version + 1 WHERE id = $1 RETURNING version").bind(target.id).bind(json!(fields)).fetch_one(&mut *tx).await.map_err(unknown)?)
        };
        let result = Reverted {
            version,
            at: cx.now(),
        };
        self.record(
            tx,
            p.id,
            Operation::Revert,
            &Settled::Reverted(result.clone()),
            &mode,
        )
        .await?;
        Ok(result)
    }
    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        self.controls.settled.notify_one();
        if let Some(error) = self.controls.settle_error.lock().unwrap().take() {
            return Err(SettleError(error));
        }
        let cx = Ctx::system("fixture.settle", Arc::new(wrapt_core::time::SystemClock));
        let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
            .await
            .map_err(|e| SettleError(e.to_string()))?;
        let (_, result) = self
            .ledger(&mut tx, id, op)
            .await
            .map_err(|e| SettleError(e.to_string()))?;
        if let Some(result) = result {
            return serde_json::from_value(result).map_err(|e| SettleError(e.to_string()));
        }
        if self
            .controls
            .settle_uncertain
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(Settled::Uncertain);
        }
        sqlx::query("UPDATE fx_widgets.review_ledger SET fenced_through = greatest(fenced_through, $3) WHERE proposal_id = $1 AND operation = $2").bind(id.as_uuid()).bind(op.as_str()).bind(i64::try_from(through.0).map_err(|e| SettleError(e.to_string()))?).execute(&mut *tx).await.map_err(|e| SettleError(e.to_string()))?;
        tx.commit().await.map_err(|e| SettleError(e.to_string()))?;
        Ok(Settled::NotApplied)
    }
    async fn render_diff(&self, cx: &Ctx, p: &ProposalView) -> Result<DiffDoc, ApplyError> {
        if let Some(target) = &p.target {
            let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(unknown)?;
            let readable = self
                .graph
                .entity_acl(&mut tx, cx.principal(), &[target.id])
                .await
                .map_err(unknown)?
                .contains_key(&target.id);
            tx.rollback().await.map_err(unknown)?;
            if !readable {
                return Err(ApplyError::Refused {
                    code: ErrorCode::NotFound,
                    message: "target unavailable".into(),
                });
            }
        } else if !wrapt_authz::module_readable(cx.principal(), "crm") {
            return Err(ApplyError::Refused {
                code: ErrorCode::NotFound,
                message: "target unavailable".into(),
            });
        }
        let fields = Self::changes(p)?;
        let before = |field: &str| -> Value {
            p.applied
                .as_ref()
                .and_then(|a| a.inverse.get(field))
                .or_else(|| p.validated.as_ref().and_then(|v| v.get(field)))
                .cloned()
                .unwrap_or_else(|| {
                    if p.class == ProposalClass::LongText {
                        p.payload["before_md"].clone()
                    } else {
                        p.payload["changes"]
                            .as_array()
                            .and_then(|cs| cs.iter().find(|c| c["field"] == field))
                            .map(|c| c["before"].clone())
                            .unwrap_or(Value::Null)
                    }
                })
        };
        let after = |field: &str, proposed: &Value| {
            p.edits
                .as_ref()
                .and_then(|e| e.get(field))
                .cloned()
                .unwrap_or_else(|| proposed.clone())
        };
        let readable = |field: &str| {
            field != "email"
                || wrapt_authz::effective_classes(cx.principal()).contains(DataClass::CrmPii)
        };
        Ok(match p.class {
            ProposalClass::EntityPatch => DiffDoc::EntityPatch {
                rows: fields
                    .iter()
                    .filter(|(f, _)| readable(f))
                    .map(|(f, value)| {
                        let edited = p.edits.as_ref().is_some_and(|e| e.get(f).is_some());
                        DiffRow {
                            field: f.clone(),
                            label: f.clone(),
                            value_type: DiffValueType::Text,
                            before: before(f),
                            after: after(f, value),
                            source: None,
                            confidence: None,
                            edited: edited.then_some(true),
                            proposed: edited.then(|| value.clone()),
                        }
                    })
                    .collect(),
            },
            ProposalClass::EntityCreate => DiffDoc::EntityCreate {
                entity_kind: "fixture".into(),
                fields: fields
                    .iter()
                    .filter(|(f, _)| readable(f))
                    .map(|(f, v)| DiffField {
                        label: f.clone(),
                        value: v.clone(),
                        value_type: "text".into(),
                    })
                    .collect(),
            },
            ProposalClass::LongText => {
                let field = p.payload["field"].as_str().unwrap_or("body");
                if !readable(field) {
                    return Ok(DiffDoc::LongText {
                        field: field.into(),
                        before_md: String::new(),
                        after_md: String::new(),
                        proposed_md: None,
                    });
                }
                let proposed = &fields[field];
                DiffDoc::LongText {
                    field: field.into(),
                    before_md: before(field).as_str().unwrap_or("").into(),
                    after_md: after(field, proposed).as_str().unwrap_or("").into(),
                    proposed_md: p
                        .edits
                        .as_ref()
                        .map(|_| proposed.as_str().unwrap_or("").into()),
                }
            }
            ProposalClass::OutboundAction => DiffDoc::OutboundAction {
                channel: "web".into(),
                text: p.payload["text"].as_str().unwrap_or("").into(),
                limit: None,
                send_at: None,
                recipients: None,
                cc: None,
                subject: None,
                sender: None,
            },
        })
    }
}

impl super::http::Api {
    pub async fn propose(&self, token: &str, draft: &ProposalDraft) -> super::http::Reply {
        let key = Uuid::now_v7().to_string();
        self.call_with(
            token,
            "POST",
            "/api/v1/review/proposals",
            "/api/v1/review/proposals",
            Some(serde_json::to_value(draft).unwrap()),
            "application/json",
            &[("Idempotency-Key", &key)],
        )
        .await
    }
    pub async fn proposal(&self, token: &str, key: &str) -> super::http::Reply {
        self.call(
            token,
            "GET",
            "/api/v1/review/proposals/{key}",
            &format!("/api/v1/review/proposals/{key}"),
            None,
        )
        .await
    }
    pub async fn proposals(&self, token: &str, query: &str) -> super::http::Reply {
        self.call(
            token,
            "GET",
            "/api/v1/review/proposals",
            &format!("/api/v1/review/proposals?{query}"),
            None,
        )
        .await
    }
    pub async fn decide_proposal(
        &self,
        token: &str,
        key: &str,
        action: &str,
        body: Value,
        version: Option<i64>,
    ) -> super::http::Reply {
        let tag = format!("\"{}\"", version.unwrap_or(1));
        let idem = Uuid::now_v7().to_string();
        let mut headers = vec![("Idempotency-Key", idem.as_str())];
        if version.is_some() {
            headers.push(("If-Match", tag.as_str()));
        }
        self.call_with(
            token,
            "POST",
            &format!("/api/v1/review/proposals/{{key}}:{action}"),
            &format!("/api/v1/review/proposals/{key}:{action}"),
            Some(body),
            "application/json",
            &headers,
        )
        .await
    }
}

impl ReviewFx {
    pub async fn view(&self, p: &Proposal) -> ProposalView {
        let stored = self.stored(p.id).await;
        ProposalView {
            id: p.id,
            key: p.key,
            kind: p.kind.clone(),
            class: p.class,
            state: p.state,
            target: p.target_ref.as_ref().map(|reference| Target {
                reference: reference.clone(),
                id: serde_json::from_value(stored["target_id"].clone()).unwrap(),
            }),
            base_version: p.base_version,
            payload: stored["payload"].clone(),
            edits: None,
            validated: None,
            applied: None,
            proposer: p.proposer.clone(),
            created_by: p.created_by,
        }
    }
    pub async fn agent_with_guards(&self, policies: Value) -> Ctx {
        use wrapt_identity::{Binding, NewAgentGrant};
        let cx = self.ctx(1);
        let mut tx = Tx::begin(&self.deps.db, wrapt_identity::SCHEMA, &cx)
            .await
            .unwrap();
        let grant = self
            .deps
            .identity
            .agent_grants()
            .issue(
                &mut tx,
                &cx,
                NewAgentGrant {
                    tools: None,
                    on_behalf_of: user(1),
                    subject: "TH-1".parse().unwrap(),
                    scopes: vec![
                        "review:write".parse().unwrap(),
                        "crm:write".parse().unwrap(),
                    ],
                    data_classes: vec![],
                    resource_limit: None,
                    toolsets: vec![],
                    policies: policies.clone(),
                    binding: Binding::Sandbox,
                    sandbox_id: Some(Uuid::now_v7().to_string()),
                    expires_at: self.in_hours(24),
                    project_id: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut p = self
            .agent_ctx_with(1, "TH-1", &["review:write", "crm:write"], None)
            .principal()
            .clone();
        let scope = p.agent.as_mut().unwrap();
        scope.grant_id = grant.id;
        scope.policies = serde_json::from_value(policies).unwrap();
        let actor = wrapt_core::actor::Actor::Agent {
            user_id: user(1),
            agent: wrapt_core::actor::AgentInfo {
                kind: wrapt_core::actor::AgentKind::Thread,
                reference: "TH-1".parse().unwrap(),
                grant_id: grant.id,
                provider: "codex".into(),
            },
        };
        Ctx::builder(actor, p, self.clock.clone()).build().unwrap()
    }
}

struct ReviewReplayGuard {
    db: wrapt_db::Db,
    graph: Graph,
    clock: Arc<dyn wrapt_core::time::Clock>,
}
impl wrapt_http::idempotency::ReplayGuard for ReviewReplayGuard {
    fn may_replay<'a>(
        &'a self,
        current: &'a wrapt_core::auth::Authenticated,
        stored: &'a wrapt_http::idempotency::StoredOutcome,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<bool, wrapt_http::ApiError>> + Send + 'a>,
    > {
        Box::pin(async move {
            if !wrapt_authz::module_readable(&current.principal, "review") {
                return Ok(false);
            }
            let cx = Ctx::builder(
                current.actor(),
                current.principal.as_ref().clone(),
                self.clock.clone(),
            )
            .build()
            .map_err(|_| wrapt_http::ApiError::from_code(ErrorCode::Internal))?;
            let mut tx = Tx::begin(&self.db, wrapt_shell::SCHEMA, &cx)
                .await
                .map_err(|_| wrapt_http::ApiError::from_code(ErrorCode::Internal))?;
            let readable = self
                .graph
                .entity_acl(&mut tx, &current.principal, &stored.resource_ids)
                .await
                .map_err(|_| wrapt_http::ApiError::from_code(ErrorCode::Internal))?;
            Ok(stored
                .resource_ids
                .iter()
                .all(|id| readable.contains_key(id)))
        })
    }
}
impl ReviewFx {
    pub fn replay_api(&self) -> super::http::Api {
        self.build_api(None, true)
    }
    pub fn api_with_principal(
        &self,
        principal: wrapt_core::principal::Principal,
    ) -> super::http::Api {
        self.build_api(Some(principal), false)
    }
    fn build_api(
        &self,
        extra: Option<wrapt_core::principal::Principal>,
        idempotency: bool,
    ) -> super::http::Api {
        use wrapt_http::{HttpConfig, HttpContext, layers, openapi, problems};
        let parts = wrapt_shell::routes(self.deps.clone()).split().unwrap();
        let doc = openapi::finish(parts.openapi);
        let spec = super::spec::Spec::new(&doc);
        let router = parts
            .router
            .merge(problems::router())
            .merge(openapi::spec_route(doc));
        let mut auth = super::http::authenticator();
        if let Some(principal) = extra {
            auth = auth.with_token(
                "extra-review",
                wrapt_core::auth::Authenticated {
                    principal: Arc::new(principal),
                    credential_id: Uuid::now_v7(),
                    access_fingerprint: "fixture-extra-review".into(),
                    csrf_token: None,
                },
            );
        }
        let mut context = HttpContext::new(
            HttpConfig::new("https://wrapt.example"),
            Arc::new(auth),
            self.clock.clone(),
        )
        .panic_on_late_render(true);
        if idempotency {
            context = context.with_idempotency(
                self.deps.db.clone(),
                Some(Arc::new(ReviewReplayGuard {
                    db: self.deps.db.clone(),
                    graph: self.deps.graph.clone(),
                    clock: self.clock.clone(),
                })),
            );
        }
        super::http::Api {
            app: layers::apply(router, &parts.routes, Arc::new(context)),
            spec,
        }
    }
}
