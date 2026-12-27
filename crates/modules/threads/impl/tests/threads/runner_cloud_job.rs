//! OV4d C2 (plan 2026-12-03 D4 step 4): the reconcile job `threads.cloud_servers`. Times come from
//! the test clock; the provider is the in-memory `FakeCloud`.

use serde_json::json;
use wrapt_integrations_api::{CallCtx, CloudError};
use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_threads::runner::cloud::reconcile;

use super::runner_cloud::{create, request, state_of, token_spent};
use super::runner_pairing::count;
use super::support::cloud::user_connection;
use super::support::http::Api;
use super::support::*;

const MIN: i64 = 60;

async fn run(fx: &Fx) -> usize {
    reconcile(&fx.deps).await.unwrap()
}

#[test]
fn the_job_is_threads_cloud_servers_every_minute() {
    let schedule = wrapt_threads::cloud_servers_schedule();
    assert_eq!(schedule.kind, "threads.cloud_servers");
    assert_eq!(schedule.cron, "* * * * *");
}

#[tokio::test]
async fn a_server_whose_answer_was_lost_is_found_by_its_tag() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.lose_the_answer(true);
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert_eq!(fx.cloud.servers().len(), 1, "the provider did create it");
    assert_eq!(
        state_of(fx, "cloud-1").await,
        ("requested".to_owned(), None)
    );

    // Not yet: the request itself may still be in flight.
    fx.advance(MIN);
    run(fx).await;
    assert!(fx.cloud.calls_of("find_by_tag").is_empty());

    fx.advance(2 * MIN);
    run(fx).await;
    let found = fx.cloud.servers()[0].provider_ref.clone();
    assert_eq!(
        state_of(fx, "cloud-1").await,
        ("creating".to_owned(), Some(found))
    );
    let calls = fx.cloud.calls_of("find_by_tag");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].connection, Some(fx.cloud.org()));
    assert_eq!(
        calls[0].ctx,
        CallCtx::System {
            connection: fx.cloud.org()
        }
    );
    assert!(
        calls[0]
            .target
            .as_deref()
            .unwrap()
            .starts_with("wrapt-server-")
    );
}

#[tokio::test]
async fn a_server_no_provider_knows_after_ten_minutes_fails_and_frees_its_name() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Unreachable));
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 202, "{}", r.body);
    fx.advance(5 * MIN);
    run(fx).await;
    assert_eq!(
        state_of(fx, "cloud-1").await.0,
        "requested",
        "not before ten minutes"
    );
    assert!(!token_spent(fx, "cloud-1").await);
    fx.advance(6 * MIN);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed");
    assert!(token_spent(fx, "cloud-1").await);
    let error: Option<String> =
        sqlx::query_scalar("SELECT error FROM threads.cloud_server WHERE name = 'cloud-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(error.unwrap().contains("did not create"));
    let failed = super::runner_pairing::audit_rows(fx, "threads.runner_server_create_failed").await;
    assert_eq!(failed.len(), 1);
    // The name is free again.
    fx.cloud.fail_create(None);
    let again = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(again.status, 201, "{}", again.body);
}

#[tokio::test]
async fn an_unreachable_provider_leaves_the_server_for_the_next_run() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Unreachable));
    create(&api, request(&api, "cloud-1")).await;
    fx.cloud.fail_find(Some(CloudError::Unreachable));
    fx.advance(20 * MIN);
    run(fx).await;
    assert_eq!(
        state_of(fx, "cloud-1").await.0,
        "requested",
        "it could not be looked up, so it is not judged missing"
    );
    fx.cloud.fail_find(None);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed");
}

#[tokio::test]
async fn a_creating_server_becomes_running_with_its_address() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.start_creating();
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "creating");
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.activate(&droplet, "203.0.113.44");
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
    let ip: Option<String> =
        sqlx::query_scalar("SELECT public_ipv4 FROM threads.cloud_server WHERE name = 'cloud-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(ip.as_deref(), Some("203.0.113.44"));
    let actions: Vec<String> = fx
        .events("threads.runner.changed")
        .await
        .iter()
        .map(|row| {
            sqlx::Row::get::<serde_json::Value, _>(row, "payload")["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert!(
        actions.contains(&"server_running".to_owned()),
        "{actions:?}"
    );
    let read = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &format!("/api/v1/admin/runner-servers/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(read.body["state"], "running");
    assert_eq!(read.body["public_ipv4"], "203.0.113.44");
}

#[tokio::test]
async fn a_server_deleted_while_creating_fails_and_one_deleted_while_running_is_gone() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.start_creating();
    create(&api, request(&api, "cloud-1")).await;
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.delete_outside(&droplet);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed");
    assert!(token_spent(fx, "cloud-1").await);

    fx.cloud.start_creating();
    create(&api, request(&api, "cloud-2")).await;
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.activate(&droplet, "203.0.113.45");
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-2").await.0, "running");
    fx.cloud.delete_outside(&droplet);
    fx.advance(11 * MIN);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-2").await.0, "gone");
    // Its profiles are not retired automatically; and "gone" ends the name's reservation? No:
    // only `requested`, `creating` and `running` reserve it.
    assert_eq!(
        count(
            fx,
            "SELECT count(*) FROM threads.cloud_server WHERE state = 'gone'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_running_server_is_looked_at_most_every_ten_minutes() {
    let api = Api::new().await;
    let fx = &api.fx;
    create(&api, request(&api, "cloud-1")).await;
    run(fx).await; // creating -> running
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
    let gets = || fx.cloud.calls_of("get").len();
    let after_first = gets();
    fx.advance(3 * MIN);
    run(fx).await;
    fx.advance(3 * MIN);
    run(fx).await;
    assert_eq!(gets(), after_first, "no look inside ten minutes");
    fx.advance(5 * MIN);
    run(fx).await;
    assert_eq!(gets(), after_first + 1);
}

#[tokio::test]
async fn the_job_uses_only_the_connection_on_the_row() {
    let api = Api::new().await;
    let fx = &api.fx;
    let mine = fx.cloud.add(user_connection("Dana's own account", user(4)));
    let _theirs = fx
        .cloud
        .add(user_connection("Someone's own account", user(5)));
    let mut body = request(&api, "cloud-1");
    body["connection"] = json!(mine.as_uuid());
    fx.cloud.lose_the_answer(true);
    let r = create(&api, body).await;
    assert_eq!(r.status, 202, "{}", r.body);
    let before = fx.cloud.calls().len();
    fx.advance(3 * MIN);
    run(fx).await;
    fx.advance(11 * MIN);
    run(fx).await;
    let job_calls: Vec<_> = fx.cloud.calls().into_iter().skip(before).collect();
    assert!(!job_calls.is_empty());
    for call in &job_calls {
        assert_eq!(call.connection, Some(mine), "{call:?}");
        assert_eq!(call.ctx, CallCtx::System { connection: mine }, "{call:?}");
    }
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
}

#[tokio::test]
async fn an_aws_server_whose_token_expired_unclaimed_fails_and_frees_the_name() {
    let fx = Fx::new().await;
    let now = fx.now();
    let token = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.runner_pairing_token (id, token_hash, profile, created_at, created_by, expires_at)
         VALUES ($1, $2, 'aws-1', $3, $4, $5)",
    )
    .bind(token)
    .bind(vec![7_u8; 32])
    .bind(now)
    .bind(user(4).as_uuid())
    .bind(plus(now, 60 * MIN))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let server = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, token_id, tag, created_by, created_at, updated_at)
         VALUES ($1, 'aws', 'aws-1', 'eu-central-1', 't3.large', 'requested', $2, $3, $4, $5, $5)",
    )
    .bind(server)
    .bind(token)
    .bind(format!("wrapt-server-{server}"))
    .bind(user(4).as_uuid())
    .bind(now)
    .execute(fx.test.admin())
    .await
    .unwrap();
    fx.advance(30 * MIN);
    run(&fx).await;
    assert_eq!(
        state_of(&fx, "aws-1").await.0,
        "requested",
        "the token is still good"
    );
    fx.advance(31 * MIN);
    run(&fx).await;
    assert_eq!(state_of(&fx, "aws-1").await.0, "failed");
    let error: Option<String> =
        sqlx::query_scalar("SELECT error FROM threads.cloud_server WHERE name = 'aws-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(error.unwrap().contains("not paired"));
    assert!(
        fx.cloud.calls().is_empty(),
        "AWS rows never touch a provider API"
    );
}

#[tokio::test]
async fn the_registered_job_runs_the_reconcile() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Unreachable));
    create(&api, request(&api, "cloud-1")).await;
    fx.cloud.fail_create(None);
    fx.advance(11 * MIN);
    let (spec, handler) = wrapt_threads::cloud_servers_job(fx.deps.clone());
    let jobs = Jobs::builder(fx.clock.clone())
        .queue(QueueSpec::new("maintenance", 2))
        .job_kind(spec, handler)
        .schedule(wrapt_threads::cloud_servers_schedule())
        .build()
        .unwrap();
    jobs.sync(fx.test.db(), &fx.system_cx(), Generation(1))
        .await
        .unwrap();
    let mut tx = fx.tx().await;
    jobs.enqueue(&mut tx, JobDraft::new("threads.cloud_servers", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed");
}

// --- T8: the firewall and the address follow the droplet (laptop) -------------------------------

use super::runner_cloud::{laptop_api, laptop_api_on, laptop_row};

#[tokio::test]
async fn the_firewall_waits_for_the_droplet_and_the_address_for_its_ip() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    fx.cloud.start_creating();
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    // The droplet exists but has no address yet: its firewall is made, no address is published.
    let (_, address, _, _, fw, ip) = laptop_row(fx, "cloud-1").await;
    assert_eq!((address, fw.as_deref(), ip), (None, Some("fw-1"), None));
    run(fx).await;
    assert_eq!(laptop_row(fx, "cloud-1").await.1, None);
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.activate(&droplet, "127.0.0.1");
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
    assert_eq!(
        laptop_row(fx, "cloud-1").await.1,
        Some(format!("127.0.0.1:{}", l.port))
    );
    // One firewall call only: it already existed.
    assert_eq!(fx.cloud.firewall_calls().len(), 1);
    l.world.stop().await;
}

#[tokio::test]
async fn a_running_server_gets_its_firewall_without_waiting_for_the_ten_minute_recheck() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    // The firewall fails at the create and in the first job step, which also makes it running.
    fx.cloud.fail_firewall(CloudError::Unreachable, 2);
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "running");
    assert_eq!(laptop_row(fx, "cloud-1").await.4, None);
    let gets = fx.cloud.calls_of("get").len();
    // Seconds later, far inside the recheck interval: the firewall is retried at once.
    fx.advance(30);
    run(fx).await;
    let (_, address, _, _, fw, _) = laptop_row(fx, "cloud-1").await;
    assert_eq!(fw.as_deref(), Some("fw-1"));
    assert_eq!(address, Some(format!("127.0.0.1:{}", l.port)));
    assert_eq!(
        fx.cloud.calls_of("get").len(),
        gets,
        "the recheck did not run"
    );
    // Once everything is in place the job calls the firewall no more.
    let calls = fx.cloud.calls_of("ensure_firewall").len();
    fx.advance(30);
    run(fx).await;
    assert_eq!(fx.cloud.calls_of("ensure_firewall").len(), calls);
    l.world.stop().await;
}

#[tokio::test]
async fn a_server_found_again_by_its_tag_gets_its_firewall() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    fx.cloud.lose_the_answer(true);
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 202, "{}", r.body);
    assert!(
        fx.cloud.firewall_calls().is_empty(),
        "no droplet reference yet"
    );
    fx.advance(3 * MIN);
    run(fx).await;
    assert_eq!(state_of(fx, "cloud-1").await.0, "creating");
    let (_, address, _, _, fw, _) = laptop_row(fx, "cloud-1").await;
    assert_eq!(fw.as_deref(), Some("fw-1"));
    assert_eq!(address, Some(format!("127.0.0.1:{}", l.port)));
    l.world.stop().await;
}

#[tokio::test]
async fn a_laptop_server_pairs_end_to_end_over_the_link() {
    use super::runner_cloud::token_in;
    use super::runner_join::{TokenMachine, await_joined};
    use super::runner_pairing::meta;

    // The server's pairing listener, before the server exists: its port is the join port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let l = laptop_api_on(port).await;
    let (api, fx) = (&l.api, &l.api.fx);
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    // The machine starts with the token the user data carries and waits.
    let token = token_in(&fx.cloud.user_data());
    let mut m = meta();
    m.link = Some(vec![1]);
    let machine = TokenMachine::on(
        fx,
        listener,
        &token,
        m,
        std::sync::Arc::new(wrapt_runner_pairing::MachineKey::generate().unwrap()),
    )
    .await;
    // Wrapt dials the published address and records the pairing.
    let token_id: uuid::Uuid =
        sqlx::query_scalar("SELECT token_id FROM threads.cloud_server WHERE name = 'cloud-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let pairing = await_joined(fx, token_id).await;
    run(fx).await;
    // Wrapt joins it again while its link is not up; the pairing id is always the same.
    let joins = machine.joins();
    assert!(!joins.is_empty());
    assert!(joins.iter().all(|j| j.pairing_id == pairing.to_string()));
    let got = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &format!("/api/v1/admin/runner-servers/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(got.body["state"], "running", "{}", got.body);
    assert_eq!(got.body["pairing"]["state"], "pending", "{}", got.body);
    assert_eq!(got.body["join"]["state"], "joined", "{}", got.body);
    let direction: Option<String> =
        sqlx::query_scalar("SELECT link_direction FROM threads.runner_pairing WHERE id = $1")
            .bind(pairing)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(direction.as_deref(), Some("wrapt_dials"));
    drop(machine);
    l.world.stop().await;
}
