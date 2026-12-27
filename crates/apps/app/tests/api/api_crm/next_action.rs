//! The next-action write path against the real Tasks service (CC4 E1, D8): `:setNextAction`
//! creates and updates a `sales` task, retries create one task, Tasks being off answers `503`,
//! and `:close … complete` completes the task durably through `crm.complete_task`.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const SET: &str = "/api/v1/deals/{key}:setNextAction";

impl World {
    pub async fn set_next(&self, deal: &str, body: Value) -> (u16, Value) {
        self.call(
            &self.maya,
            "POST",
            SET,
            &format!("/api/v1/deals/{deal}:setNextAction"),
            Some(body),
        )
        .await
    }

    pub async fn task_of(&self, key: &str) -> Value {
        let (s, b) = self
            .get(
                &self.maya,
                "/api/v1/tasks/{key}",
                &format!("/api/v1/tasks/{key}"),
            )
            .await;
        assert_eq!(s, 200, "{b}");
        b
    }

    pub async fn deal_of(&self, who: &super::fixture::Browser, key: &str) -> Value {
        let (s, b) = self
            .get(who, "/api/v1/deals/{key}", &format!("/api/v1/deals/{key}"))
            .await;
        assert_eq!(s, 200, "{b}");
        b
    }

    pub async fn task_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM tasks.task")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    /// The payloads of one event type, oldest first.
    pub async fn event_payloads(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id",
        )
        .bind(kind)
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    /// Turns a module's kill switch on or off through the admin API.
    pub async fn gate(&self, key: &str, on: bool) {
        let (s, b) = self
            .call(
                &self.maya,
                "PATCH",
                "/api/v1/admin/settings/{key}",
                &format!("/api/v1/admin/settings/{key}"),
                Some(json!({"value": {"all": on}})),
            )
            .await;
        assert_eq!(s, 200, "{b}");
        self.t.app.platform.settings.load().await.unwrap();
    }

    /// Runs the due jobs once; with `clock`, waits out retry delays.
    pub async fn run_jobs(&self, clock: bool) -> wrapt_testkit::jobs::DrainReport {
        let opts = if clock {
            DrainOptions::new().with_clock(self.t.clock.clone())
        } else {
            DrainOptions::new()
        };
        drain_until_idle(&self.t.app.jobs, &self.t.app.platform.db, opts)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn the_first_set_creates_a_sales_task_and_a_retry_creates_one() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "req-1"});
    let (s, deal) = w.set_next("D-1", body.clone()).await;
    assert_eq!(s, 200, "{deal}");
    let na = &deal["next_action"];
    assert_eq!(na["task_key"], "T-1", "{deal}");
    assert_eq!(na["kind"], "follow_up");
    assert_eq!(na["due"], "2026-11-02");
    assert_eq!(na["suggested"], false);
    let task = w.task_of("T-1").await;
    assert_eq!(task["type"], "sales");
    assert_eq!(task["title"], "Follow-up: Kestrel Robotics");
    assert_eq!(task["due_date"], "2026-11-02");
    assert_eq!(task["custom"]["company"], "C-1");
    assert_eq!(task["custom"]["next_action_kind"], "follow_up");
    assert_eq!(task["source"]["ref"], "D-1");
    assert_eq!(task["source"]["meta"]["next_action"], "follow_up");
    assert_eq!(task["assignee_id"], MAYA.to_string());
    let deal_id = deal["id"].as_str().unwrap();
    assert_eq!(
        task["idempotency_key"],
        format!("crm:next_action:{deal_id}:req-1")
    );
    // The same request again changes nothing.
    let (s, again) = w.set_next("D-1", body).await;
    assert_eq!(s, 200, "{again}");
    assert_eq!(again["next_action"]["task_key"], "T-1");
    assert_eq!(w.task_count().await, 1);
    // The mirror is written once: one `next_action_changed`, naming only the deal.
    let events = w.event_payloads("crm.deal.next_action_changed").await;
    assert_eq!(events, [json!({"deal": "D-1"})]);
}

#[tokio::test]
async fn a_second_set_updates_due_title_and_kind_in_place() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, first) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"}),
        )
        .await;
    assert_eq!(s, 200, "{first}");
    let (s, second) = w
        .set_next(
            "D-1",
            json!({"kind": "meeting", "due": "2026-11-09", "request_id": "r2"}),
        )
        .await;
    assert_eq!(s, 200, "{second}");
    assert_eq!(w.task_count().await, 1, "no second task");
    let task = w.task_of("T-1").await;
    assert_eq!(task["due_date"], "2026-11-09");
    assert_eq!(task["custom"]["next_action_kind"], "meeting");
    assert_eq!(
        task["title"], "Meeting: Kestrel Robotics",
        "a default title follows the kind"
    );
    assert_eq!(second["next_action"]["kind"], "meeting");
    assert_eq!(second["next_action"]["due"], "2026-11-09");
    assert!(second["version"].as_i64() > first["version"].as_i64());
    // A title given by the caller is kept by a later set without one.
    let (s, third) = w
        .set_next(
            "D-1",
            json!({"kind": "meeting", "due": "2026-11-10", "title": "Renewal call", "request_id": "r3"}),
        )
        .await;
    assert_eq!(s, 200, "{third}");
    assert_eq!(w.task_of("T-1").await["title"], "Renewal call");
    let (s, _) = w
        .set_next(
            "D-1",
            json!({"kind": "meeting", "due": "2026-11-11", "request_id": "r4"}),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(w.task_of("T-1").await["title"], "Renewal call");
    assert_eq!(w.task_count().await, 1);
}

#[tokio::test]
async fn the_assignee_falls_back_from_deal_owner_to_company_owner_to_the_caller() {
    let w = World::new().await;
    // C-1: the deal has an owner; C-2: only the company has one; C-3: neither.
    w.company(json!({"name": "Alpha Works", "owner_id": MAYA, "deal": {"owner_id": TOM}}))
        .await;
    w.company(json!({"name": "Beta Works", "owner_id": TOM, "deal": {}}))
        .await;
    w.company(json!({"name": "Gamma Works", "deal": {}})).await;
    for (deal, task, expected) in [
        ("D-1", "T-1", TOM),
        ("D-2", "T-2", TOM),
        ("D-3", "T-3", MAYA),
    ] {
        let (s, b) = w
            .set_next(
                deal,
                json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r"}),
            )
            .await;
        assert_eq!(s, 200, "{deal}: {b}");
        assert_eq!(
            w.task_of(task).await["assignee_id"],
            expected.to_string(),
            "{deal}"
        );
    }
}

#[tokio::test]
async fn tasks_being_off_answers_503_and_leaves_the_deal_unchanged() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let before = w.deal_of(&w.maya, "D-1").await;
    w.gate("tasks.enabled", false).await;
    let (s, b) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"}),
        )
        .await;
    assert_eq!(s, 503, "{b}");
    w.gate("tasks.enabled", true).await;
    assert_eq!(w.task_count().await, 0);
    assert_eq!(w.deal_of(&w.maya, "D-1").await, before);
    // Invalid input is a 422 and a closed deal has no next action.
    let (s, b) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": ""}),
        )
        .await;
    assert_eq!(s, 422, "{b}");
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    let (s, b) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r2"}),
        )
        .await;
    assert_eq!(s, 422, "{b}");
}

#[tokio::test]
async fn close_with_complete_completes_the_task_once_tasks_is_back() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let (s, b) = w
        .set_next(
            "D-1",
            json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"}),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    // Tasks goes off before the job runs: the first attempt fails and is retried later.
    let (s, closed) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "won", "next_actions": "complete"})),
        )
        .await;
    assert_eq!(s, 200, "{closed}");
    assert_eq!(closed["status"], "won");
    assert!(
        closed["next_action"].is_null(),
        "a closed deal has no next action"
    );
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'crm.complete_task' AND state IN ('available', 'retryable')",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(queued, 1, "the job is committed with the close");
    assert_eq!(w.task_of("T-1").await["status"], "todo");
    w.gate("tasks.enabled", false).await;
    let report = w.run_jobs(false).await;
    assert_eq!(report.retried, 1, "{report:?}");
    w.gate("tasks.enabled", true).await;
    assert_eq!(
        w.task_of("T-1").await["status"],
        "todo",
        "not completed yet"
    );
    let report = w.run_jobs(true).await;
    assert!(
        report.by_kind.get("crm.complete_task") >= Some(&1),
        "{report:?}"
    );
    assert_eq!(w.task_of("T-1").await["status"], "done");
    // Running it again is a success, not an error: the task is already done.
    let (s, _) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "lost", "next_actions": "complete"})),
        )
        .await;
    assert_eq!(s, 200);
    let report = w.run_jobs(true).await;
    assert_eq!((report.discarded, report.retried), (0, 0), "{report:?}");
    assert_eq!(w.task_of("T-1").await["status"], "done");
}

#[tokio::test]
async fn close_with_keep_leaves_the_task_open() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    w.set_next(
        "D-1",
        json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "r1"}),
    )
    .await;
    let (s, b) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/deals/{key}:close",
            "/api/v1/deals/D-1:close",
            Some(json!({"outcome": "won"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.run_jobs(true).await;
    assert_eq!(w.task_of("T-1").await["status"], "todo");
}

/// A replayed `:setNextAction` is refused once the caller can no longer read
/// the task its first response carried (ADR-0004, OR-25).
#[tokio::test]
async fn a_replay_is_refused_after_the_task_access_narrowed() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    let body = json!({"kind": "follow_up", "due": "2026-11-02", "request_id": "req-1"});
    let send = || {
        w.send(
            &w.maya,
            "POST",
            SET,
            "/api/v1/deals/D-1:setNextAction",
            &[("Idempotency-Key", "narrow-1")],
            Some(body.clone()),
        )
    };
    let first = send().await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["next_action"]["task_key"], "T-1");
    // The task becomes readable by Tom only; Maya's access to the deal is unchanged.
    let task = w.task_of("T-1").await;
    sqlx::query("UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$2::uuid] WHERE id = $1")
        .bind(task["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap())
        .bind(TOM.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let replay = send().await;
    assert_eq!(replay.status, 409, "{}", replay.body);
    let text = replay.body.to_string();
    assert!(
        !text.contains("T-1") && !text.contains("follow_up") && !text.contains("2026-11-02"),
        "{text}"
    );
}
