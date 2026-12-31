//! System endpoint access control and response contracts.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use serde_json::json;
use support::admin::{audit_count, check, post};
use support::settings::SettingsApi;
#[tokio::test]
async fn reads_are_admin_only_and_match_openapi() {
    let api = SettingsApi::new().await;
    check(
        &api,
        support::get("/api/v1/admin/jobs"),
        "/api/v1/admin/jobs",
        401,
    )
    .await;
    check(
        &api,
        api.tom.request("GET", "/api/v1/admin/jobs", None),
        "/api/v1/admin/jobs",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya.request("GET", "/api/v1/admin/jobs", None),
        "/api/v1/admin/jobs",
        200,
    )
    .await;
    assert!(body["items"].is_array());
    check(
        &api,
        support::get("/api/v1/admin/queues"),
        "/api/v1/admin/queues",
        401,
    )
    .await;
    check(
        &api,
        api.tom.request("GET", "/api/v1/admin/queues", None),
        "/api/v1/admin/queues",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya.request("GET", "/api/v1/admin/queues", None),
        "/api/v1/admin/queues",
        200,
    )
    .await;
    assert!(body["items"].is_array());
    check(
        &api,
        support::get("/api/v1/admin/workflows"),
        "/api/v1/admin/workflows",
        401,
    )
    .await;
    check(
        &api,
        api.tom.request("GET", "/api/v1/admin/workflows", None),
        "/api/v1/admin/workflows",
        403,
    )
    .await;
    let body = check(
        &api,
        api.maya.request("GET", "/api/v1/admin/workflows", None),
        "/api/v1/admin/workflows",
        200,
    )
    .await;
    assert!(body["items"].is_array());
}

#[tokio::test]
async fn queue_pause_resume_are_audited_only_on_change() {
    let api = SettingsApi::new().await;
    for verb in ["pause", "pause", "resume", "resume"] {
        let path = format!("/api/v1/admin/queues/bulk:{verb}");
        let template = format!("/api/v1/admin/queues/{{name}}:{verb}");
        check(&api, post(&api, &path, None), &template, 200).await;
    }
    assert_eq!(audit_count(&api, "jobs.queue.paused").await, 1);
    assert_eq!(audit_count(&api, "jobs.queue.resumed").await, 1);
    check(
        &api,
        post(&api, "/api/v1/admin/queues/unknown:pause", None),
        "/api/v1/admin/queues/{name}:pause",
        404,
    )
    .await;
}

const JOB: &str = "/api/v1/admin/jobs/{id}";
const FLOW: &str = "/api/v1/admin/workflows/{id}";
async fn seed_job(api: &SettingsApi, n: u128, state: &str) -> uuid::Uuid {
    support::admin::sync_jobs(api).await;
    let id = uuid::Uuid::from_u128(n);
    sqlx::query("INSERT INTO jobs.job(id,queue,kind,args,state,attempt,max_attempts,run_at,actor,correlation_id,errors,progress,created_at,updated_at) VALUES($1,'bulk','search.backfill',$2,$3,1,3,$4,$5,$1,$6,$7,$4,$4)")
        .bind(id).bind(json!({"email":"maya@wrapt.example","token":"fictional-secret"})).bind(state).bind(wrapt_core::time::Clock::now(&*api.t.clock))
        .bind(json!({"type":"user","user_id":support::MAYA,"extra":"fictional-secret"}))
        .bind(json!([{"attempt":1,"at":"2026-10-25T12:00:00Z","code":"retryable","message":"fictional-secret maya@wrapt.example"}]))
        .bind(json!({"pct":42,"note":"fictional-secret"})).execute(api.t.test.admin()).await.unwrap();
    id
}
fn content_free(body: &serde_json::Value) {
    let text = body.to_string();
    for secret in [
        "fictional-secret",
        "maya@wrapt.example",
        "message",
        "progress_note",
        "payload",
        "outcome",
        "cancel_reason",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
}
#[tokio::test]
async fn job_metadata_pagination_retry_states_cancel_step_up_and_atomic_audits() {
    let api = SettingsApi::new().await;
    for (n, state) in [
        (1, "retryable"),
        (2, "discarded"),
        (3, "cancelled"),
        (4, "available"),
        (5, "running"),
        (6, "completed"),
    ] {
        let id = seed_job(&api, n, state).await;
        let path = format!("/api/v1/admin/jobs/{id}");
        let body = check(&api, api.maya.request("GET", &path, None), JOB, 200).await;
        content_free(&body);
        assert_eq!(body["args_keys"], json!(["email", "token"]));
        assert_eq!(body["progress_pct"], 42.0);
        assert_eq!(body["errors"][0]["code"], "retryable");
        let path = format!("{path}:retry");
        let code = if n <= 3 { 200 } else { 409 };
        content_free(
            &check(
                &api,
                post(&api, &path, None),
                "/api/v1/admin/jobs/{id}:retry",
                code,
            )
            .await,
        );
    }
    assert_eq!(audit_count(&api, "jobs.job.retried").await, 3);
    let list = "/api/v1/admin/jobs?limit=2&queue=bulk";
    let first = check(
        &api,
        api.maya.request("GET", list, None),
        "/api/v1/admin/jobs",
        200,
    )
    .await;
    content_free(&first);
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = check(
        &api,
        api.maya
            .request("GET", &format!("{list}&cursor={cursor}"), None),
        "/api/v1/admin/jobs",
        200,
    )
    .await;
    assert_ne!(first["items"][1]["id"], next["items"][0]["id"]);
    check(
        &api,
        api.maya.request(
            "GET",
            &format!("/api/v1/admin/jobs?queue=default&cursor={cursor}"),
            None,
        ),
        "/api/v1/admin/jobs",
        400,
    )
    .await;
    let path = format!("/api/v1/admin/jobs/{}:cancel", uuid::Uuid::from_u128(4));
    check(
        &api,
        post(&api, &path, None),
        "/api/v1/admin/jobs/{id}:cancel",
        200,
    )
    .await;
    assert_eq!(audit_count(&api, "jobs.job.cancelled").await, 1);
    support::admin::advance(&api);
    let body = check(
        &api,
        post(&api, &path, None),
        "/api/v1/admin/jobs/{id}:cancel",
        403,
    )
    .await;
    assert_eq!(body["code"], "step_up_required");
}
#[tokio::test]
async fn workflow_metadata_never_exposes_data_steps_signals_or_cancellation_reason() {
    let api = SettingsApi::new().await;
    let job = seed_job(&api, 1, "available").await;
    let run = uuid::Uuid::from_u128(10);
    sqlx::query("INSERT INTO jobs.workflow_run(id,kind,version,subject_ref,state,step,seq,data,current_job_id,actor,correlation_id,error,started_at,updated_at) VALUES($1,'tasks.flow',1,'T-1','running','start',1,$2,$3,$4,$1,'fictional-secret',now(),now())")
        .bind(run).bind(json!({"private":"fictional-secret"})).bind(job).bind(json!({"type":"user","user_id":support::MAYA})).execute(api.t.test.admin()).await.unwrap();
    sqlx::query("UPDATE jobs.job SET workflow_run_id=$1 WHERE id=$2")
        .bind(run)
        .bind(job)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO jobs.workflow_signal(id,run_id,name,payload,actor,received_at) VALUES($1,$2,'ready',$3,'{}',now())").bind(uuid::Uuid::from_u128(11)).bind(run).bind(json!({"private":"fictional-secret"})).execute(api.t.test.admin()).await.unwrap();
    sqlx::query("UPDATE jobs.workflow_run SET seq=2 WHERE id=$1")
        .bind(run)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO jobs.workflow_step(run_id,seq,step,attempt,state,outcome,error,job_id,started_at,finished_at,applied_at) VALUES($1,1,'prepare',1,'committed',$2,'fictional-secret',$3,now(),now(),now())")
        .bind(run).bind(json!({"private":"fictional-secret"})).bind(uuid::Uuid::from_u128(12)).execute(api.t.test.admin()).await.unwrap();
    let path = format!("/api/v1/admin/workflows/{run}");
    content_free(&check(&api, api.maya.request("GET", &path, None), FLOW, 200).await);
    content_free(
        &check(
            &api,
            api.maya.request(
                "GET",
                "/api/v1/admin/workflows?kind=tasks.flow&state=running&subject=T-1&limit=1",
                None,
            ),
            "/api/v1/admin/workflows",
            200,
        )
        .await,
    );
    content_free(
        &check(
            &api,
            post(
                &api,
                &format!("{path}:cancel"),
                Some(json!({"reason":"fictional-secret"})),
            ),
            "/api/v1/admin/workflows/{id}:cancel",
            200,
        )
        .await,
    );
    assert_eq!(audit_count(&api, "jobs.workflow.cancelled").await, 1);
    let details: serde_json::Value = sqlx::query_scalar(
        "SELECT details FROM audit.entry WHERE action='jobs.workflow.cancelled'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    content_free(&details);
    let stored: String = sqlx::query_scalar("SELECT error FROM jobs.workflow_run WHERE id=$1")
        .bind(run)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, "fictional-secret");
    support::admin::advance(&api);
    check(
        &api,
        post(
            &api,
            &format!("{path}:cancel"),
            Some(json!({"reason":"fictional-secret"})),
        ),
        "/api/v1/admin/workflows/{id}:cancel",
        403,
    )
    .await;
    let document = api.spec.document();
    for schema in [
        "Job",
        "JobAttempt",
        "WorkflowRun",
        "WorkflowStep",
        "WorkflowSignal",
        "WorkflowDetail",
    ] {
        let props = &document["components"]["schemas"][schema]["properties"];
        for key in [
            "args", "message", "progress", "data", "outcome", "payload", "error", "reason",
        ] {
            assert!(props.get(key).is_none(), "schema {schema} exposes {key}");
        }
    }
}
#[tokio::test]
async fn workflow_cancel_commits_pending_completion_without_cancellation_audit() {
    let api = SettingsApi::new().await;
    let job = seed_job(&api, 1, "available").await;
    let run = uuid::Uuid::from_u128(10);
    sqlx::query("INSERT INTO jobs.workflow_run(id,kind,version,subject_ref,state,step,seq,data,current_job_id,actor,correlation_id,started_at,updated_at) VALUES($1,'tasks.flow',1,'T-1','running','start',1,'{}',$2,$3,$1,now(),now())")
        .bind(run).bind(job).bind(json!({"type":"user","user_id":support::MAYA})).execute(api.t.test.admin()).await.unwrap();
    sqlx::query("UPDATE jobs.job SET workflow_run_id=$1 WHERE id=$2")
        .bind(run)
        .bind(job)
        .execute(api.t.test.admin())
        .await
        .unwrap();
    // The step committed its decision, but the worker stopped before applying it.
    sqlx::query("INSERT INTO jobs.workflow_step(run_id,seq,step,attempt,state,outcome,job_id,started_at,finished_at) VALUES($1,1,'start',1,'committed',$2,$3,now(),now())")
        .bind(run).bind(json!({"next":"Complete","data":{"recovered":true},"jobs":[]})).bind(job)
        .execute(api.t.test.admin()).await.unwrap();

    let body = check(
        &api,
        post(
            &api,
            &format!("/api/v1/admin/workflows/{run}:cancel"),
            Some(json!({"reason":"Fictional cancellation"})),
        ),
        "/api/v1/admin/workflows/{id}:cancel",
        409,
    )
    .await;
    assert_eq!(body["code"], "conflict");
    assert_eq!(audit_count(&api, "jobs.workflow.cancelled").await, 0);
    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM jobs.workflow_run r WHERE id=$1")
            .bind(run)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        stored["state"], "completed",
        "recovery was rolled back: {stored}"
    );
    assert_eq!(stored["data"], json!({"recovered":true}));
    assert!(!stored["finished_at"].is_null());
    assert!(stored["current_job_id"].is_null());
    assert!(stored["error"].is_null());
    let applied: bool = sqlx::query_scalar(
        "SELECT applied_at IS NOT NULL FROM jobs.workflow_step WHERE run_id=$1 AND seq=1",
    )
    .bind(run)
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert!(applied);
    let path = format!("/api/v1/admin/workflows/{run}");
    let view = check(&api, api.maya.request("GET", &path, None), FLOW, 200).await;
    assert_eq!(view["run"]["state"], "completed");
}

#[tokio::test]
async fn audit_failure_rolls_back_job_queue_and_workflow_mutations() {
    let api = SettingsApi::new().await;
    let id = seed_job(&api, 1, "retryable").await;
    // One failure for each of the three requests below.
    for _ in 0..3 {
        wrapt_testkit::faults::raise_once(api.t.test.admin(), "audit.entry", "42501")
            .await
            .unwrap();
    }
    let path = format!("/api/v1/admin/jobs/{id}:retry");
    let response = support::send(&api.app, post(&api, &path, None), None).await;
    assert_eq!(response.status(), 500);
    let state: String = sqlx::query_scalar("SELECT state FROM jobs.job WHERE id=$1")
        .bind(id)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "retryable");
    let response = support::send(
        &api.app,
        post(&api, "/api/v1/admin/queues/bulk:pause", None),
        None,
    )
    .await;
    assert_eq!(response.status(), 500);
    let paused: bool = sqlx::query_scalar("SELECT paused FROM jobs.queue WHERE name='bulk'")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert!(!paused);
    let run = uuid::Uuid::from_u128(20);
    sqlx::query("INSERT INTO jobs.workflow_run(id,kind,version,subject_ref,state,step,seq,data,current_job_id,actor,correlation_id,started_at,updated_at) VALUES($1,'tasks.flow',1,'T-1','running','start',1,'{}',$2,$3,$1,now(),now())")
        .bind(run).bind(id).bind(json!({"type":"user","user_id":support::MAYA})).execute(api.t.test.admin()).await.unwrap();
    let path = format!("/api/v1/admin/workflows/{run}:cancel");
    let response = support::send(
        &api.app,
        post(
            &api,
            &path,
            Some(json!({"reason":"Fictional cancellation"})),
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 500);
    let state: String = sqlx::query_scalar("SELECT state FROM jobs.workflow_run WHERE id=$1")
        .bind(run)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "running");
    let steps: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.workflow_step WHERE run_id=$1")
        .bind(run)
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(steps, 0);
    assert_eq!(audit_count(&api, "jobs.workflow.cancelled").await, 0);
    assert_eq!(audit_count(&api, "jobs.job.retried").await, 0);
    assert_eq!(audit_count(&api, "jobs.queue.paused").await, 0);
}

#[tokio::test]
async fn each_job_queue_and_workflow_route_refuses_agents_members_and_maintenance_writes() {
    let api = SettingsApi::new().await;
    let id = uuid::Uuid::from_u128(1);
    let get_job = format!("/api/v1/admin/jobs/{id}");
    let retry = format!("{get_job}:retry");
    let cancel = format!("{get_job}:cancel");
    let get_flow = format!("/api/v1/admin/workflows/{id}");
    let cancel_flow = format!("{get_flow}:cancel");
    let routes = [
        ("GET", "/api/v1/admin/jobs", "/api/v1/admin/jobs", None),
        ("GET", get_job.as_str(), JOB, None),
        (
            "POST",
            retry.as_str(),
            "/api/v1/admin/jobs/{id}:retry",
            None,
        ),
        (
            "POST",
            cancel.as_str(),
            "/api/v1/admin/jobs/{id}:cancel",
            None,
        ),
        ("GET", "/api/v1/admin/queues", "/api/v1/admin/queues", None),
        (
            "POST",
            "/api/v1/admin/queues/bulk:pause",
            "/api/v1/admin/queues/{name}:pause",
            None,
        ),
        (
            "POST",
            "/api/v1/admin/queues/bulk:resume",
            "/api/v1/admin/queues/{name}:resume",
            None,
        ),
        (
            "GET",
            "/api/v1/admin/workflows",
            "/api/v1/admin/workflows",
            None,
        ),
        ("GET", get_flow.as_str(), FLOW, None),
        (
            "POST",
            cancel_flow.as_str(),
            "/api/v1/admin/workflows/{id}:cancel",
            Some(json!({"reason":"Fictional test cancellation"})),
        ),
    ];
    support::admin::agents_refused(&api, &routes).await;
    for (method, path, template, body) in &routes {
        check(
            &api,
            api.tom.request(method, path, body.clone()),
            template,
            403,
        )
        .await;
    }
    check(&api, api.maya.request("GET", &get_job, None), JOB, 404).await;
    check(&api, api.maya.request("GET", &get_flow, None), FLOW, 404).await;
    check(
        &api,
        post(&api, &retry, None),
        "/api/v1/admin/jobs/{id}:retry",
        404,
    )
    .await;
    check(
        &api,
        post(&api, &cancel, None),
        "/api/v1/admin/jobs/{id}:cancel",
        404,
    )
    .await;
    check(
        &api,
        post(
            &api,
            &cancel_flow,
            Some(json!({"reason":"Fictional test cancellation"})),
        ),
        "/api/v1/admin/workflows/{id}:cancel",
        404,
    )
    .await;
    for query in ["state=invalid", "limit=0", "limit=101", "cursor=invalid"] {
        check(
            &api,
            api.maya
                .request("GET", &format!("/api/v1/admin/jobs?{query}"), None),
            "/api/v1/admin/jobs",
            400,
        )
        .await;
    }
    for query in ["state=invalid", "limit=0", "limit=101"] {
        check(
            &api,
            api.maya
                .request("GET", &format!("/api/v1/admin/workflows?{query}"), None),
            "/api/v1/admin/workflows",
            400,
        )
        .await;
    }
    support::admin::maintenance(&api).await;
    for (method, path, template, body) in &routes {
        if *method == "POST" {
            check(&api, post(&api, path, body.clone()), template, 503).await;
        }
    }
}

#[tokio::test]
async fn an_unbound_jobs_handle_returns_service_unavailable() {
    let mut api = SettingsApi::new().await;
    api.t.app.platform.late_jobs = wrapt_jobs::LateJobs::new();
    api.app = support::http_app(&api.t);
    for path in [
        "/api/v1/admin/jobs",
        "/api/v1/admin/queues",
        "/api/v1/admin/workflows",
    ] {
        let body = check(&api, api.maya.request("GET", path, None), path, 503).await;
        assert_eq!(body["code"], "service_unavailable");
    }
    let path = "/api/v1/admin/search:reindex";
    check(
        &api,
        post(&api, path, Some(json!({"mode":"full"}))),
        path,
        503,
    )
    .await;
}

#[tokio::test]
async fn repeated_running_job_cancellation_is_an_audit_no_op() {
    let api = SettingsApi::new().await;
    let id = seed_job(&api, 1, "running").await;
    let path = format!("/api/v1/admin/jobs/{id}:cancel");
    for _ in 0..2 {
        let body = check(
            &api,
            post(&api, &path, None),
            "/api/v1/admin/jobs/{id}:cancel",
            200,
        )
        .await;
        assert_eq!(body["state"], "running");
    }
    assert_eq!(audit_count(&api, "jobs.job.cancelled").await, 1);
}
