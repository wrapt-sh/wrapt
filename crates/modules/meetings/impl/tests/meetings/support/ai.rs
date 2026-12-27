//! Scripted model answers for the insight passes and helpers over what the steps stored.
#![allow(dead_code, clippy::unwrap_used)]

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_ai_api::testing::{Method, RecordedInput};
use wrapt_ai_api::{AiCallId, AiError, AiResult, Provenance, StopReason, Usage};
use wrapt_core::Timestamp;

use super::Fx;
use super::notes::{NoteSpec, ts};

/// A successful model answer carrying `value`, with fixed usage.
pub fn ok(value: Value) -> Result<AiResult<Value>, AiError> {
    Ok(AiResult {
        value,
        provenance: Provenance {
            ai_call_id: AiCallId::new(),
            model: "claude-opus-5-5".to_owned(),
            prompt_id: "meetings.insights".to_owned(),
            prompt_version: 1,
            input_refs: Vec::new(),
            created_at: ts("2026-10-20T10:40:00Z"),
        },
        usage: Usage {
            input_tokens: 1_000,
            output_tokens: 200,
            ..Usage::default()
        },
        stop_reason: StopReason::EndTurn,
        served_model: "claude-opus-5-5".to_owned(),
    })
}

pub fn no_topics() -> Value {
    json!({"themes": [], "topics": []})
}

/// The growth sync's four lines are s0001 to s0004; p1 is Ada (organiser), p2 Ben, p3 Cleo.
pub fn growth_insights() -> Value {
    json!({
        "language": "en",
        "chapters": [
            {"start_segment": "s0001", "title": "Pricing page"},
            {"start_segment": "s0003", "title": "Launch checklist"}
        ],
        "decisions": [
            {"text": "Ship the pricing page this week", "evidence": ["s0002"], "refs": []}
        ],
        "action_items": [
            {"text": "Ship the pricing page", "owner": {"participant": "p2", "basis": "self_commitment"},
             "due": {"date": "2026-10-23", "phrase": "by Friday"}, "evidence": ["s0002"],
             "kind_hint": "dev", "refs": [], "owner_side": "internal"},
            {"text": "Update the launch checklist", "owner": {"participant": "p3", "basis": "self_commitment"},
             "due": null, "evidence": ["s0003"], "kind_hint": null, "refs": [], "owner_side": "internal"}
        ],
        "mentions": [],
        "salient_terms": ["pricing page", "launch checklist"]
    })
}

impl Fx {
    /// Scripts the two answers of one processing run.
    pub fn script_run(&self, insights: Value, topics: Value) {
        self.ai.push_call(ok(insights));
        self.ai.push_call(ok(topics));
    }

    /// Imports `spec` with a scripted run of `insights` (and no topics) and drains everything.
    pub async fn process(&self, spec: &NoteSpec, insights: Value) -> Uuid {
        self.script_run(insights, no_topics());
        self.put_and_sync(spec).await;
        self.meeting_of_note(spec.id).await
    }

    /// The recorded `call` variables, in call order, for `route`.
    pub fn calls_of(&self, route: &str) -> Vec<serde_json::Map<String, Value>> {
        self.ai
            .calls()
            .into_iter()
            .filter(|c| c.method == Method::Call && c.route_id == Some(route))
            .filter_map(|c| match c.input {
                RecordedInput::Call(input) => Some(input.variables),
                _ => None,
            })
            .collect()
    }

    pub async fn insights_state(&self, meeting: Uuid) -> String {
        self.meeting(meeting).await.get("insights_state")
    }

    /// Action items as `(text, state, owner_side)`, oldest first.
    pub async fn actions(&self, meeting: Uuid) -> Vec<(String, String, String)> {
        sqlx::query(
            "SELECT text, state, owner_side FROM meetings.action_item WHERE meeting_id = $1 \
             ORDER BY created_at, id",
        )
        .bind(meeting)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("text"), r.get("state"), r.get("owner_side")))
        .collect()
    }

    pub async fn decisions(&self, meeting: Uuid) -> Vec<(String, String)> {
        sqlx::query(
            "SELECT text, state FROM meetings.decision WHERE meeting_id = $1 ORDER BY created_at, id",
        )
        .bind(meeting)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("text"), r.get("state")))
        .collect()
    }

    pub async fn scalar_i64(&self, sql: &str, meeting: Uuid) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(meeting)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// A note update that delivers the same four lines a few seconds apart from where they were
    /// (a new transcript version of the same talk).
    pub fn retimed(spec: &NoteSpec) -> NoteSpec {
        use super::notes::{Line, Who};
        let mut spec = spec.clone();
        spec.updated = "2026-10-20T11:45:00Z";
        let line = |who, text, at, secs| Line {
            who,
            text,
            at,
            secs,
        };
        spec.lines = vec![
            line(
                Who::Me,
                "Welcome everyone, let us start with the pricing page.",
                "2026-10-20T10:00:05Z",
                6,
            ),
            line(
                Who::Named("Ben Example"),
                "I can ship the pricing page by Friday.",
                "2026-10-20T10:00:24Z",
                5,
            ),
            line(
                Who::Named("Cleo Example"),
                "Then I will update the launch checklist.",
                "2026-10-20T10:00:46Z",
                5,
            ),
            line(Who::Other, "Sounds good to me.", "2026-10-20T10:01:20Z", 2),
        ];
        spec
    }

    pub fn now(&self) -> Timestamp {
        use wrapt_core::time::Clock;
        self.clock.now()
    }
}

/// A small valid answer for a two-line note: one chapter, no decisions or items.
pub fn quiet_insights() -> Value {
    json!({
        "language": "en",
        "chapters": [{"start_segment": "s0001", "title": "Weekly review"}],
        "decisions": [],
        "action_items": [],
        "mentions": [],
        "salient_terms": []
    })
}

/// The scripted model with a gate: a call to the held route answers as scripted, but only after
/// the test releases it. The test learns that the call is in flight from `entered`.
pub struct HoldAi {
    pub inner: std::sync::Arc<wrapt_ai_api::testing::ScriptedAi>,
    hold: std::sync::Mutex<Option<(&'static str, std::sync::Arc<tokio::sync::Notify>)>>,
    pub entered: std::sync::Arc<tokio::sync::Notify>,
}

impl HoldAi {
    pub fn new(inner: std::sync::Arc<wrapt_ai_api::testing::ScriptedAi>) -> Self {
        Self {
            inner,
            hold: std::sync::Mutex::new(None),
            entered: std::sync::Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Holds the next call of `route`; the returned handle releases it.
    pub fn hold(&self, route: &'static str) -> std::sync::Arc<tokio::sync::Notify> {
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        *self.hold.lock().unwrap() = Some((route, release.clone()));
        release
    }
}

#[async_trait::async_trait]
impl wrapt_ai_api::AiService for HoldAi {
    fn route_status(&self, route_id: &str) -> wrapt_ai_api::RouteStatus {
        self.inner.route_status(route_id)
    }

    async fn call(
        &self,
        cx: &wrapt_core::Ctx,
        route: &'static wrapt_ai_api::RouteSpec,
        input: wrapt_ai_api::CallInput,
    ) -> Result<AiResult<Value>, AiError> {
        let answer = self.inner.call(cx, route, input).await;
        let release = {
            let mut hold = self.hold.lock().unwrap();
            match hold.as_ref() {
                Some((id, _)) if *id == route.id => hold.take().map(|(_, r)| r),
                _ => None,
            }
        };
        if let Some(release) = release {
            self.entered.notify_one();
            release.notified().await;
        }
        answer
    }

    async fn stream(
        &self,
        cx: &wrapt_core::Ctx,
        route: &'static wrapt_ai_api::RouteSpec,
        input: wrapt_ai_api::CallInput,
    ) -> Result<wrapt_ai_api::AiStream, AiError> {
        self.inner.stream(cx, route, input).await
    }

    async fn agent_loop(
        &self,
        cx: &wrapt_core::Ctx,
        route: &'static wrapt_ai_api::RouteSpec,
        toolbelt: &dyn wrapt_ai_api::Toolbelt,
        limits: wrapt_ai_api::LoopLimits,
        input: wrapt_ai_api::AgentInput,
    ) -> Result<wrapt_ai_api::AgentOutcome, AiError> {
        self.inner
            .agent_loop(cx, route, toolbelt, limits, input)
            .await
    }

    async fn batch_submit(
        &self,
        cx: &wrapt_core::Ctx,
        route: &'static wrapt_ai_api::RouteSpec,
        items: Vec<wrapt_ai_api::BatchItem>,
    ) -> Result<wrapt_ai_api::BatchId, AiError> {
        self.inner.batch_submit(cx, route, items).await
    }

    async fn batch_status(
        &self,
        cx: &wrapt_core::Ctx,
        batch: &wrapt_ai_api::BatchId,
    ) -> Result<wrapt_ai_api::BatchStatus, AiError> {
        self.inner.batch_status(cx, batch).await
    }

    async fn batch_results(
        &self,
        cx: &wrapt_core::Ctx,
        route: &'static wrapt_ai_api::RouteSpec,
        batch: &wrapt_ai_api::BatchId,
        originals: &dyn wrapt_ai_api::BatchOriginals,
    ) -> Result<Vec<wrapt_ai_api::BatchItemResult>, AiError> {
        self.inner.batch_results(cx, route, batch, originals).await
    }

    async fn batch_cancel(
        &self,
        cx: &wrapt_core::Ctx,
        batch: &wrapt_ai_api::BatchId,
    ) -> Result<(), AiError> {
        self.inner.batch_cancel(cx, batch).await
    }
}
