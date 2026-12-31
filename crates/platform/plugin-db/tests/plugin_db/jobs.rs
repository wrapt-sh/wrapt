//! Jobs, leader locks and workflows of a plugin, and its tries to reach those of another one.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::time::{Clock, SystemClock};

use crate::support::*;

fn now() -> Timestamp {
    SystemClock.now()
}

fn at(now: Timestamp, seconds: i64) -> Timestamp {
    Timestamp::from_microsecond(now.as_microsecond() + seconds * 1_000_000).unwrap()
}

async fn queues(w: &World) {
    sqlx::query("INSERT INTO jobs.queue (name, max_concurrency, updated_at) VALUES ('tasks', 10, now()), ('notes', 10, now()), ('ai', 10, now()) ON CONFLICT DO NOTHING")
        .execute(w.db.admin())
        .await
        .unwrap();
}

/// The queue of the plugin a kind belongs to.
fn queue_of(kind: &str) -> &'static str {
    if kind.starts_with("notes.") {
        "notes"
    } else {
        "tasks"
    }
}

fn job(kind: &str, args: &Value) -> Value {
    json!({"id": Uuid::now_v7(), "queue": queue_of(kind), "kind": kind, "args": args, "priority": 2,
        "max_attempts": 3, "actor": {"type": "system"}, "correlation_id": Uuid::from_u128(7)})
}

async fn enqueue(pool: &PgPool, job: Value) -> Result<Option<(Uuid, bool)>, sqlx::Error> {
    let now = now();
    sqlx::query_as("SELECT id, created FROM wrapt_api_v1.job_enqueue($1, $2, $2)")
        .bind(job)
        .bind(at(now, -1))
        .fetch_optional(pool)
        .await
}

async fn claim(
    pool: &PgPool,
    kinds: Option<&[&str]>,
    worker: &str,
) -> Result<Vec<(Uuid, String, Value, i64)>, sqlx::Error> {
    let now = now();
    sqlx::query_as(
        "SELECT id, kind, args, attempt FROM wrapt_api_v1.job_claim($1, $2, 10, $3, $4, $5)",
    )
    .bind(queue_of(kinds.map_or("", |k| k[0])))
    .bind(kinds.map(|k| k.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>()))
    .bind(worker)
    .bind(at(now, 300))
    .bind(now)
    .fetch_all(pool)
    .await
}

/// Everything about one job that a stranger could have changed.
async fn row(w: &World, id: Uuid) -> Value {
    sqlx::query_scalar("SELECT to_jsonb(j) FROM jobs.job j WHERE id = $1")
        .bind(id)
        .fetch_one(w.db.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_plugin_queues_and_runs_its_own_jobs() {
    let w = world().await;
    queues(&w).await;
    let mut draft = job("tasks.sweep", &json!({"n": 1}));
    draft["unique_key"] = json!("once");
    let (id, created) = enqueue(&w.tasks, draft.clone()).await.unwrap().unwrap();
    assert!(created);
    draft["id"] = json!(Uuid::now_v7());
    assert_eq!(enqueue(&w.tasks, draft).await.unwrap(), Some((id, false)));

    let due: Option<Timestamp> =
        sqlx::query_scalar("SELECT wrapt_api_v1.job_next_due('tasks', ARRAY['tasks.sweep'])")
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert!(due.unwrap() <= now());
    let claimed = claim(&w.tasks, Some(&["tasks.sweep"]), "w1").await.unwrap();
    assert_eq!(claimed, [(id, "tasks.sweep".into(), json!({"n": 1}), 1)]);

    let now = now();
    let cancel: Option<bool> =
        sqlx::query_scalar("SELECT wrapt_api_v1.job_heartbeat($1, 'w1', 1, $2, $3)")
            .bind(id)
            .bind(at(now, 300))
            .bind(now)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(cancel, Some(false));
    let noted: bool =
        sqlx::query_scalar("SELECT wrapt_api_v1.job_progress($1, 'w1', 1, '{\"done\": 5}', $2)")
            .bind(id)
            .bind(now)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert!(noted);
    let ended: (String, Option<Uuid>) = sqlx::query_as(
        "SELECT * FROM wrapt_api_v1.job_finish($1, 'w1', 1, 'completed', 1, NULL, true, '[]', $2)",
    )
    .bind(id)
    .bind(now)
    .fetch_one(&w.tasks)
    .await
    .unwrap();
    assert_eq!(ended, ("completed".into(), None));
    let seen: (String, Value) =
        sqlx::query_as("SELECT state, progress FROM wrapt_api_v1.my_job WHERE id = $1")
            .bind(id)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(seen, ("completed".into(), json!({"done": 5})));
}

#[tokio::test]
async fn a_plugin_cannot_queue_claim_or_read_the_jobs_of_another_one() {
    let w = world().await;
    queues(&w).await;
    let mut secret = job("notes.sweep", &json!({"secret": "of notes"}));
    secret["unique_key"] = json!("same");
    let (theirs, _) = enqueue(&w.notes, secret).await.unwrap().unwrap();

    for kind in ["notes.sweep", "threads.run", "jobs.workflow_signal"] {
        assert_eq!(
            code(enqueue(&w.tasks, job(kind, &json!({}))).await),
            REFUSED,
            "{kind}"
        );
        assert_eq!(
            code(claim(&w.tasks, Some(&[kind]), "x").await),
            REFUSED,
            "{kind}"
        );
        assert_eq!(
            code(claim(&w.tasks, Some(&["tasks.sweep", kind]), "x").await),
            REFUSED
        );
        let due = sqlx::query_scalar::<_, Option<Timestamp>>(
            "SELECT wrapt_api_v1.job_next_due('tasks', ARRAY[$1])",
        )
        .bind(kind)
        .fetch_one(&w.tasks)
        .await;
        assert_eq!(code(due), REFUSED, "{kind}");
    }
    assert_eq!(
        code(claim(&w.tasks, None, "x").await),
        REFUSED,
        "no kinds is all kinds"
    );
    let mut other_queue = job("tasks.sweep", &json!({}));
    other_queue["queue"] = json!("ai");
    assert_eq!(
        code(enqueue(&w.tasks, other_queue).await),
        REFUSED,
        "a queue it did not ask for"
    );
    assert_eq!(
        claim(&w.tasks, Some(&["tasks.sweep"]), "x").await.unwrap(),
        []
    );

    // The same unique key: neither in the way of the other plugin's job, nor told its id.
    let mut mine = job("tasks.sweep", &json!({}));
    mine["unique_key"] = json!("same");
    mine["schedule_name"] = json!("notes.nightly");
    let (id, created) = enqueue(&w.tasks, mine).await.unwrap().unwrap();
    assert!(created && id != theirs);
    assert_eq!(row(&w, id).await["schedule_name"], Value::Null);

    let seen: Vec<(Uuid, Value)> = sqlx::query_as("SELECT id, args FROM wrapt_api_v1.my_job")
        .fetch_all(&w.tasks)
        .await
        .unwrap();
    assert_eq!(seen, [(id, json!({}))]);
}

#[tokio::test]
async fn a_plugin_cannot_touch_a_running_job_of_another_one_even_knowing_its_worker() {
    let w = world().await;
    queues(&w).await;
    let (id, _) = enqueue(&w.notes, job("notes.sweep", &json!({})))
        .await
        .unwrap()
        .unwrap();
    claim(&w.notes, Some(&["notes.sweep"]), "w1").await.unwrap();
    let before = row(&w, id).await;
    let now = now();

    let kept: Option<bool> =
        sqlx::query_scalar("SELECT wrapt_api_v1.job_heartbeat($1, 'w1', 1, $2, $2)")
            .bind(id)
            .bind(now)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(kept, None);
    let noted: bool = sqlx::query_scalar("SELECT wrapt_api_v1.job_progress($1, 'w1', 1, '{}', $2)")
        .bind(id)
        .bind(now)
        .fetch_one(&w.tasks)
        .await
        .unwrap();
    assert!(!noted);
    let ended: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT * FROM wrapt_api_v1.job_finish($1, 'w1', 1, 'completed', 1, NULL, true, '[]', $2)",
    )
    .bind(id)
    .bind(now)
    .fetch_optional(&w.tasks)
    .await
    .unwrap();
    assert_eq!(ended, None);
    let cancelled = sqlx::query("SELECT * FROM wrapt_api_v1.job_cancel($1, $2)")
        .bind(id)
        .bind(now)
        .execute(&w.tasks)
        .await;
    assert_eq!(code(cancelled), REFUSED);
    assert_eq!(row(&w, id).await, before);
}

#[tokio::test]
async fn the_purge_cancels_the_jobs_of_the_plugin_only_and_counts_the_running_ones() {
    let w = world().await;
    queues(&w).await;
    for n in 0..3 {
        enqueue(&w.tasks, job("tasks.sweep", &json!({"n": n})))
            .await
            .unwrap();
    }
    let (theirs, _) = enqueue(&w.notes, job("notes.sweep", &json!({})))
        .await
        .unwrap()
        .unwrap();
    let now = now();
    let one: Uuid = sqlx::query_scalar(
        "SELECT id FROM wrapt_api_v1.job_claim('tasks', ARRAY['tasks.sweep'], 1, 'w', $1, $2)",
    )
    .bind(at(now, 300))
    .bind(now)
    .fetch_one(&w.tasks)
    .await
    .unwrap();
    for cancelled in [2, 0] {
        let done: (i64, i64) = sqlx::query_as("SELECT * FROM wrapt_api_v1.job_cancel_mine($1)")
            .bind(now)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
        assert_eq!(done, (cancelled, 1));
    }
    assert_eq!(row(&w, one).await["state"], "running");
    assert_eq!(row(&w, theirs).await["state"], "available");
}

#[tokio::test]
async fn leader_locks_are_those_of_the_plugins_own_modules() {
    let w = world().await;
    let now = now();
    let take = |pool: PgPool, name: &'static str| async move {
        sqlx::query_as::<_, (String, i64)>(
            "SELECT * FROM wrapt_api_v1.singleton_acquire(ARRAY[$1], 'me', $2, $3)",
        )
        .bind(name)
        .bind(at(now, 60))
        .bind(now)
        .fetch_all(&pool)
        .await
    };
    for name in ["tasks.sync", "events.consumer.tasks.github"] {
        assert_eq!(
            take(w.tasks.clone(), name).await.unwrap(),
            [(name.to_owned(), 1)]
        );
        assert_eq!(take(w.tasks.clone(), name).await.unwrap(), [], "it is held");
    }
    for name in [
        "notes.sync",
        "events.consumer.notes.x",
        "jobs.scheduler",
        "events.publisher",
        "events.consumer.events.activity",
    ] {
        assert_eq!(code(take(w.tasks.clone(), name).await), REFUSED, "{name}");
        let kept = sqlx::query("SELECT * FROM wrapt_api_v1.singleton_heartbeat('me', ARRAY[$1], ARRAY[1::bigint], $2, $2)")
            .bind(name)
            .bind(now)
            .execute(&w.tasks)
            .await;
        assert_eq!(code(kept), REFUSED, "{name}");
        let released = sqlx::query("SELECT wrapt_api_v1.singleton_release($1, 'me', 1, $2)")
            .bind(name)
            .bind(now)
            .execute(&w.tasks)
            .await;
        assert_eq!(code(released), REFUSED, "{name}");
    }
}

async fn start(pool: &PgPool, kind: &str) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::now_v7();
    sqlx::query("SELECT wrapt_api_v1.workflow_start($1, now())")
        .bind(
            json!({"id": id, "kind": kind, "version": 1, "subject_ref": "T-1", "step": "first",
            "data": {}, "job_id": Uuid::now_v7(), "actor": {"type": "system"},
            "correlation_id": Uuid::from_u128(7)}),
        )
        .execute(pool)
        .await?;
    Ok(id)
}

async fn add_job(pool: &PgPool, job: Value) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT wrapt_api_v1.workflow_job_add($1, now(), now())")
        .bind(job)
        .execute(pool)
        .await
        .map(drop)
}

#[tokio::test]
async fn a_plugin_reaches_only_its_own_workflows() {
    let w = world().await;
    queues(&w).await;
    let mine = start(&w.tasks, "tasks.sweep").await.unwrap();
    let theirs = start(&w.notes, "notes.sweep").await.unwrap();
    assert_eq!(code(start(&w.tasks, "notes.sweep").await), REFUSED);

    let locked: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, state FROM wrapt_api_v1.workflow_lock($1)")
            .bind(mine)
            .fetch_all(&w.tasks)
            .await
            .unwrap();
    assert_eq!(locked, [(mine, "running".into())]);

    let step =
        json!({"step": "first", "attempt": 1, "state": "committed", "job_id": Uuid::now_v7()});
    for statement in [
        "SELECT id FROM wrapt_api_v1.workflow_lock($1)",
        "SELECT wrapt_api_v1.workflow_set($1, '{\"state\": \"failed\"}', now())",
        "SELECT state FROM wrapt_api_v1.workflow_step($1, 1)",
        "SELECT wrapt_api_v1.workflow_step_applied($1, 1, now())",
        "SELECT wrapt_api_v1.workflow_jobs_cancel($1, NULL, true, now())",
        "SELECT wrapt_api_v1.workflow_signal_add(gen_random_uuid(), $1, 'go', '{}', '{}', now())",
        "SELECT wrapt_api_v1.workflow_signal_take($1, 'go', 1, now())",
        "SELECT name FROM wrapt_api_v1.workflow_signal($1, 1)",
    ] {
        let tried = sqlx::query(statement).bind(theirs).execute(&w.tasks).await;
        assert_eq!(code(tried), REFUSED, "{statement}");
        sqlx::query(statement)
            .bind(mine)
            .execute(&w.tasks)
            .await
            .unwrap_or_else(|e| panic!("{statement}: {e}"));
    }
    let tried = sqlx::query("SELECT wrapt_api_v1.workflow_step_add($1, 1, $2, now())")
        .bind(theirs)
        .bind(&step)
        .execute(&w.tasks)
        .await;
    assert_eq!(code(tried), REFUSED);
    for first in [true, false] {
        let added: bool =
            sqlx::query_scalar("SELECT wrapt_api_v1.workflow_step_add($1, 2, $2, now())")
                .bind(mine)
                .bind(&step)
                .fetch_one(&w.tasks)
                .await
                .unwrap();
        assert_eq!(added, first, "a step ends once");
    }
}

#[tokio::test]
async fn a_job_of_a_workflow_names_the_plugins_own_run_wherever_it_names_one() {
    let w = world().await;
    queues(&w).await;
    let mine = start(&w.tasks, "tasks.sweep").await.unwrap();
    let theirs = start(&w.notes, "notes.sweep").await.unwrap();
    let of = |kind: &str, run: Value, named: Value| {
        let mut j = job(kind, &json!({"run_id": named}));
        j["run_id"] = run;
        j["step"] = json!("first");
        j
    };
    let none = Value::Null;
    add_job(&w.tasks, of("tasks.sweep", json!(mine), json!(mine)))
        .await
        .unwrap();
    for kind in [
        "tasks.sweep",
        "jobs.workflow_signal",
        "jobs.workflow_deadline",
    ] {
        add_job(&w.tasks, of(kind, none.clone(), json!(mine)))
            .await
            .unwrap();
        for (run, named) in [
            (none.clone(), json!(theirs)),
            (json!(theirs), json!(mine)),
            (json!(mine), json!(theirs)),
            (json!(theirs), json!(theirs)),
            (json!(mine), none.clone()),
            (none.clone(), none.clone()),
        ] {
            let tried = add_job(&w.tasks, of(kind, run.clone(), named.clone())).await;
            assert_eq!(code(tried), REFUSED, "{kind} {run} {named}");
        }
    }
    for kind in ["notes.sweep", "threads.run"] {
        let tried = add_job(&w.tasks, of(kind, json!(mine), json!(mine))).await;
        assert_eq!(code(tried), REFUSED, "{kind}");
    }
    let mut other_queue = of("tasks.sweep", json!(mine), json!(mine));
    other_queue["queue"] = json!("ai");
    assert_eq!(code(add_job(&w.tasks, other_queue).await), REFUSED);
}
