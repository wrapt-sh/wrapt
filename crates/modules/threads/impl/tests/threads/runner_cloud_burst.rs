//! OV5c B1-B3: temporary cloud runners. The provider is the in-memory
//! `FakeCloud`; the machine is a claim of the token found in the user data the fake received; work
//! on a profile is a sandbox row written directly. Times come from the test clock.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_api::CloudError;
use wrapt_runner_pairing::MachineKey;
use wrapt_threads::runner::cloud::reconcile;

use super::runner_cloud::{SERVERS, create, create_as, request, state_of, token_in};
use super::runner_cloud_destroy::{
    Up, Work, bare, check, destroy, destroy_as, historical, kept, meta_for, purge, release_all,
    retired, running, user_data_of, work,
};
use super::runner_pairing::{audit_rows, claim_for, post_claim};
use super::runner_pairing_guard::confirm;
use super::support::cloud::user_connection;
use super::support::http::{Api, Reply};
use super::support::*;

const MIN: i64 = 60;
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
/// The hourly price of `s-2vcpu-4gb` in the fake provider's catalogue.
const PRICE: f64 = 0.03571;

fn burst(api: &Api, name: &str) -> Value {
    let mut body = request(api, name);
    body["burst"] = json!(true);
    body
}

async fn read(api: &Api, id: Uuid) -> Reply {
    api.call_as_session(
        "sess-admin",
        "GET",
        "/api/v1/admin/runner-servers/{id}",
        &format!("{SERVERS}/{id}"),
        &[],
        None,
    )
    .await
}

async fn usage(api: &Api, id: Uuid) -> Value {
    let r = read(api, id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body["usage"].clone()
}

fn secs(value: &Value) -> i64 {
    value
        .as_str()
        .unwrap_or_else(|| panic!("a timestamp, got {value}"))
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_second()
}

fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

async fn tick(fx: &Fx) {
    reconcile(&fx.deps).await.unwrap();
}

async fn bare_burst(api: &Api, name: &str) -> Uuid {
    let r = create(api, burst(api, name)).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["id"].as_str().unwrap().parse().unwrap()
}

/// A burst server whose machine claimed its token, with the job run so the server is `running`.
async fn up_burst(api: &Api, name: &str, n: u32) -> Up {
    let id = bare_burst(api, name).await;
    claim(api, id, name, n).await
}

async fn claim(api: &Api, id: Uuid, name: &str, n: u32) -> Up {
    let fx = &api.fx;
    let token = token_in(&user_data_of(fx, name));
    let key = MachineKey::generate().unwrap();
    let m = meta_for(n);
    let c = post_claim(
        fx,
        &claim_for(fx, &key, &token, &m),
        &format!("198.51.100.{}", 10 + n),
    )
    .await;
    assert_eq!(c.status, 200, "{}", c.body);
    let pairing = c.body["pairing_id"].as_str().unwrap().parse().unwrap();
    tick(fx).await;
    assert_eq!(state_of(fx, name).await.0, "running");
    Up {
        id,
        key,
        pairing,
        meta: m,
    }
}

async fn joined_at(fx: &Fx, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM max(added_at))::bigint FROM threads.cloud_server_member
         WHERE server_id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn last_busy(fx: &Fx, id: Uuid) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM last_busy_at)::bigint FROM threads.cloud_server WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn billing_ended(fx: &Fx, id: Uuid) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM billing_ended_at)::bigint FROM threads.cloud_server WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn created_at(fx: &Fx, id: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM created_at)::bigint FROM threads.cloud_server WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// Makes `secs` pass for the server: every time on its row and its members moves back, so the
/// clock stays where it is. A session's sign-in only lasts 15 minutes of that clock, and the
/// routes that change a server need it, so a test that waits hours before removing a server ages
/// the row instead.
async fn age(fx: &Fx, id: Uuid, secs: i64) {
    sqlx::query(
        "UPDATE threads.cloud_server SET
            created_at = created_at - make_interval(secs => $2),
            updated_at = updated_at - make_interval(secs => $2),
            last_checked_at = last_checked_at - make_interval(secs => $2),
            last_busy_at = last_busy_at - make_interval(secs => $2),
            destroyed_at = destroyed_at - make_interval(secs => $2),
            billing_ended_at = billing_ended_at - make_interval(secs => $2)
         WHERE id = $1",
    )
    .bind(id)
    .bind(secs as f64)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads.cloud_server_member SET added_at = added_at - make_interval(secs => $2)
         WHERE server_id = $1",
    )
    .bind(id)
    .bind(secs as f64)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// Confirms the first pairing of a server and enables its profile.
async fn open_for_use(api: &Api, s: &Up, profile: &str) {
    let r = confirm(api, "sess-admin", s.pairing, &s.key.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = $1")
        .bind(profile)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
}

// --- B1: data and API shape ------------------------------------------------------------------

#[tokio::test]
async fn a_row_inserted_by_the_previous_release_reads_back_as_permanent() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = Uuid::now_v7();
    // OV4d's insert, byte for byte: it knows no `burst`, `last_busy_at` or `billing_ended_at`.
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, price_hourly, state, connection_id,
             connection_scope, token_id, tag, created_by, created_at, updated_at)
         VALUES ($1, 'digitalocean', 'old-1', 'fra1', 's-2vcpu-4gb', 0.03571, 'requested', $2,
                 'org', NULL, 'wrapt-server-old', NULL, now(), now())",
    )
    .bind(id)
    .bind(fx.cloud.org().as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let burst: bool = sqlx::query_scalar("SELECT burst FROM threads.cloud_server WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(!burst);
    let r = read(&api, id).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body.get("burst").is_none(), "{}", r.body);
    assert!(r.body.get("usage").is_none(), "{}", r.body);
}

#[tokio::test]
async fn creating_with_burst_stores_it_and_omitting_it_means_permanent() {
    let api = Api::new().await;
    let r = create(&api, burst(&api, "burst-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["burst"], true, "{}", r.body);
    assert!(r.body["usage"].is_object(), "{}", r.body);
    let stored: bool =
        sqlx::query_scalar("SELECT burst FROM threads.cloud_server WHERE name = 'burst-1'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert!(stored);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    assert_eq!(read(&api, id).await.body["burst"], true);

    let plain = create(&api, request(&api, "perm-1")).await;
    assert_eq!(plain.status, 201, "{}", plain.body);
    assert!(plain.body.get("burst").is_none(), "{}", plain.body);
    assert!(plain.body.get("usage").is_none(), "{}", plain.body);
    let mut explicit = request(&api, "perm-2");
    explicit["burst"] = json!(false);
    let r = create(&api, explicit).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert!(r.body.get("burst").is_none(), "{}", r.body);

    let list = api
        .call_as_session("sess-admin", "GET", SERVERS, SERVERS, &[], None)
        .await;
    let servers = list.body["servers"].as_array().unwrap();
    let find = |name: &str| servers.iter().find(|s| s["name"] == name).unwrap();
    assert_eq!(find("burst-1")["burst"], true);
    assert!(find("burst-1")["usage"].is_object());
    assert!(find("perm-1").get("burst").is_none());
    assert!(find("perm-1").get("usage").is_none());
}

#[tokio::test]
async fn an_unknown_field_is_still_refused() {
    let api = Api::new().await;
    let mut body = burst(&api, "burst-1");
    body["temporary"] = json!(true);
    let r = create(&api, body).await;
    assert_eq!(r.status, 400, "{}", r.body);
    assert_eq!(r.code(), "unknown_field");
    assert!(api.fx.cloud.calls_of("create").is_empty());
}

#[tokio::test]
async fn a_member_and_a_stale_sign_in_cannot_create_a_temporary_runner() {
    let api = Api::new().await;
    let r = create_as(&api, "sess-ann", burst(&api, "burst-1"), None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = create_as(&api, "sess-admin-old", burst(&api, "burst-1"), None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required");
    assert!(api.fx.cloud.calls_of("create").is_empty());
}

#[tokio::test]
async fn the_creation_audit_row_names_burst() {
    let api = Api::new().await;
    create(&api, burst(&api, "burst-1")).await;
    create(&api, request(&api, "perm-1")).await;
    let rows = audit_rows(&api.fx, "threads.runner_server_created").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let details: Vec<Value> = rows
        .iter()
        .map(|(_, d)| serde_json::from_str(d).unwrap())
        .collect();
    let of = |name: &str| details.iter().find(|d| d["runner"] == name).unwrap();
    assert_eq!(of("burst-1")["burst"], true);
    assert_eq!(of("perm-1")["burst"], false);
}

// --- B2: cost over transitions ---------------------------------------------------------------

#[tokio::test]
async fn the_cost_of_a_running_server_grows_with_the_clock() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare_burst(&api, "burst-1").await;
    let u = usage(&api, id).await;
    near(u["cost_so_far"].as_f64().unwrap(), 0.0);
    assert_eq!(u["cost_state"], "growing");
    near(u["price_hourly"].as_f64().unwrap(), PRICE);
    fx.advance(2 * HOUR);
    let u = usage(&api, id).await;
    near(u["cost_so_far"].as_f64().unwrap(), PRICE * 2.0);
    assert_eq!(u["cost_state"], "growing");
    fx.advance(HOUR);
    near(
        usage(&api, id).await["cost_so_far"].as_f64().unwrap(),
        PRICE * 3.0,
    );
}

#[tokio::test]
async fn a_failed_server_that_was_never_created_and_is_then_released_has_no_cost() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Refused {
        message: "You have reached your droplet limit".to_owned(),
    }));
    let r = create(&api, burst(&api, "burst-1")).await;
    assert_eq!(r.status, 422, "{}", r.body);
    let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.cloud_server WHERE name = 'burst-1'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    age(fx, id, 5 * HOUR).await;
    let r = destroy(&api, id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    let u = &r.body["usage"];
    assert!(u.get("cost_so_far").is_none(), "{u}");
    assert!(u.get("cost_state").is_none(), "{u}");
    fx.advance(DAY);
    let u = usage(&api, id).await;
    assert!(u.get("cost_so_far").is_none(), "{u}");
    assert_eq!(billing_ended(fx, id).await, None);
}

#[tokio::test]
async fn a_server_deleted_during_creation_is_final_at_its_last_sighting() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.start_creating();
    let id = bare_burst(&api, "burst-1").await;
    age(fx, id, HOUR).await;
    tick(fx).await;
    assert_eq!(state_of(fx, "burst-1").await.0, "creating");
    age(fx, id, 3 * HOUR).await;
    let seen = created_at(fx, id).await + HOUR;
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.delete_outside(&droplet);
    tick(fx).await;
    assert_eq!(state_of(fx, "burst-1").await.0, "failed");
    assert_eq!(billing_ended(fx, id).await, Some(seen));
    let u = usage(&api, id).await;
    near(u["cost_so_far"].as_f64().unwrap(), PRICE);
    assert_eq!(u["cost_state"], "final");
    fx.advance(10 * HOUR);
    let u = usage(&api, id).await;
    near(u["cost_so_far"].as_f64().unwrap(), PRICE);
    assert_eq!(u["cost_state"], "final");
}

#[tokio::test]
async fn a_server_found_gone_and_then_destroyed_keeps_the_end_it_had() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    age(fx, s.id, 2 * HOUR).await;
    tick(fx).await; // seen alive two hours after it was created
    let droplet = fx.cloud.servers()[0].provider_ref.clone();
    fx.cloud.delete_outside(&droplet);
    age(fx, s.id, 11 * MIN).await;
    tick(fx).await;
    assert_eq!(state_of(fx, "burst-1").await.0, "gone");
    let ended = billing_ended(fx, s.id).await.unwrap();
    assert_eq!(ended - created_at(fx, s.id).await, 2 * HOUR);
    let u = usage(&api, s.id).await;
    near(u["cost_so_far"].as_f64().unwrap(), PRICE * 2.0);
    assert_eq!(u["cost_state"], "final");
    // Nothing is busy or idle on a gone server.
    assert!(u.get("idle_since").is_none() && u.get("busy_threads").is_none());

    age(fx, s.id, 5 * HOUR).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    assert_eq!(
        billing_ended(fx, s.id).await,
        Some(ended - 5 * HOUR),
        "the end the server had is kept"
    );
    near(
        r.body["usage"]["cost_so_far"].as_f64().unwrap(),
        PRICE * 2.0,
    );
    assert_eq!(r.body["usage"]["cost_state"], "final");
}

#[tokio::test]
async fn a_manually_released_server_stays_at_least_and_does_not_freeze_as_final() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    age(fx, s.id, HOUR).await;
    let r = destroy(&api, s.id, "manual").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    assert_eq!(billing_ended(fx, s.id).await, None);
    for _ in 0..3 {
        let u = usage(&api, s.id).await;
        near(u["cost_so_far"].as_f64().unwrap(), PRICE);
        assert_eq!(u["cost_state"], "at_least");
        fx.advance(4 * HOUR);
        tick(fx).await;
    }
    assert_eq!(fx.cloud.servers().len(), 1, "it was not deleted");
}

// --- B2: busy and idle -----------------------------------------------------------------------

#[tokio::test]
async fn without_a_member_there_is_no_busy_and_no_idle() {
    let api = Api::new().await;
    let id = bare_burst(&api, "burst-1").await;
    let u = usage(&api, id).await;
    assert!(u.get("busy_threads").is_none(), "{u}");
    assert!(u.get("idle_since").is_none(), "{u}");
    assert!(u["as_of"].is_string());
}

#[tokio::test]
async fn with_a_member_and_no_work_it_is_idle_since_the_member_joined() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    let joined = joined_at(fx, s.id).await;
    fx.advance(3 * HOUR);
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0, "{u}");
    assert_eq!(secs(&u["idle_since"]), joined);
    assert_eq!(secs(&u["as_of"]), fx.now().as_jiff().as_second());
}

#[tokio::test]
async fn running_work_makes_it_busy_and_the_next_tick_records_when() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    fx.advance(10 * MIN);
    let (_, thread) = work(fx, "burst-1", running()).await;
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 1, "{u}");
    assert!(u.get("idle_since").is_none(), "{u}");
    assert_eq!(last_busy(fx, s.id).await, None, "reading records nothing");

    tick(fx).await;
    let seen = fx.now().as_jiff().as_second();
    assert_eq!(last_busy(fx, s.id).await, Some(seen));

    // The work ends; the idle time starts at the last tick that saw it.
    fx.advance(20 * MIN);
    sqlx::query("UPDATE threads.sandbox SET state = 'terminated' WHERE thread_id = $1")
        .bind(thread)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0, "{u}");
    assert_eq!(secs(&u["idle_since"]), seen);
    // A later tick with no work leaves it alone.
    fx.advance(HOUR);
    tick(fx).await;
    assert_eq!(last_busy(fx, s.id).await, Some(seen));
}

#[tokio::test]
async fn a_cold_suspended_thread_is_not_busy_and_a_hot_one_is() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    let cold = Work {
        state: "suspended_cold",
        desired: "cold",
        status: "suspended",
        ..kept()
    };
    work(fx, "burst-1", cold).await;
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0, "{u}");
    assert!(u["idle_since"].is_string());
    let hot = Work {
        state: "suspended_hot",
        desired: "suspended",
        status: "suspended",
        ..kept()
    };
    work(fx, "burst-1", hot).await;
    assert_eq!(usage(&api, s.id).await["busy_threads"], 1);
}

#[tokio::test]
async fn a_purge_and_a_grant_cleanup_do_not_move_the_idle_time() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    let (_, thread) = work(fx, "burst-1", kept()).await;
    age(fx, s.id, 3 * HOUR).await;
    let joined = joined_at(fx, s.id).await;
    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    // The control plane reports the release; a grant cleanup touches the row too.
    release_all(fx, "burst-1").await;
    sqlx::query(
        "UPDATE threads.sandbox SET grant_state = 'none', updated_at = now() WHERE thread_id = $1",
    )
    .bind(thread)
    .execute(fx.test.admin())
    .await
    .unwrap();
    tick(fx).await;
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0, "{u}");
    assert_eq!(secs(&u["idle_since"]), joined);
    assert_eq!(last_busy(fx, s.id).await, None);
}

#[tokio::test]
async fn a_sandbox_of_a_profile_that_is_not_a_member_never_counts() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    // Another server's profile, and a name no server serves.
    let other = up_burst(&api, "burst-2", 2).await;
    work(fx, "burst-2", running()).await;
    work(fx, "elsewhere", running()).await;
    tick(fx).await;
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0, "{u}");
    assert!(u["idle_since"].is_string());
    assert_eq!(last_busy(fx, s.id).await, None);
    assert_eq!(usage(&api, other.id).await["busy_threads"], 1);
}

#[tokio::test]
async fn a_permanent_server_has_no_usage_even_with_a_member_and_work() {
    let api = Api::new().await;
    let fx = &api.fx;
    let id = bare(&api, "perm-1").await;
    let token = token_in(&user_data_of(fx, "perm-1"));
    let key = MachineKey::generate().unwrap();
    let m = meta_for(1);
    let c = post_claim(fx, &claim_for(fx, &key, &token, &m), "198.51.100.11").await;
    assert_eq!(c.status, 200, "{}", c.body);
    tick(fx).await;
    work(fx, "perm-1", running()).await;
    tick(fx).await;
    let r = read(&api, id).await;
    assert!(r.body.get("usage").is_none(), "{}", r.body);
    assert_eq!(
        last_busy(fx, id).await,
        None,
        "a permanent server is not sampled"
    );
}

#[tokio::test]
async fn the_usage_carries_no_thread_key_title_or_owner() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    let (key, _) = work(fx, "burst-1", running()).await;
    let r = read(&api, s.id).await;
    let u = r.body["usage"].as_object().unwrap();
    let allowed = [
        "as_of",
        "busy_threads",
        "idle_since",
        "cost_so_far",
        "cost_state",
        "price_hourly",
    ];
    for k in u.keys() {
        assert!(allowed.contains(&k.as_str()), "unexpected {k}");
    }
    let text = r.body["usage"].to_string();
    assert!(
        !text.contains(&key) && !text.contains("fictional work"),
        "{text}"
    );
    assert!(!text.contains("Fictional person"), "{text}");
}

// --- B3: never automatic ---------------------------------------------------------------------

#[tokio::test]
async fn thirty_idle_days_change_nothing_and_call_the_provider_for_nothing_new() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    open_for_use(&api, &s, "burst-1").await;
    for _ in 0..30 {
        fx.advance(DAY);
        tick(fx).await;
        tick(fx).await;
    }
    assert_eq!(state_of(fx, "burst-1").await.0, "running");
    let enabled: bool =
        sqlx::query_scalar("SELECT enabled FROM threads.runner_profile WHERE name = 'burst-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(enabled);
    assert!(!retired(fx, "burst-1").await);
    assert!(fx.cloud.calls_of("destroy").is_empty());
    assert_eq!(fx.cloud.calls_of("create").len(), 1);
    assert_eq!(fx.cloud.servers().len(), 1);
    let u = usage(&api, s.id).await;
    assert_eq!(u["busy_threads"], 0);
    near(u["cost_so_far"].as_f64().unwrap(), PRICE * 30.0 * 24.0);
    assert_eq!(u["cost_state"], "growing");
}

// --- B3: removing and picking ----------------------------------------------------------------

#[tokio::test]
async fn removing_waits_for_kept_work_then_retires_the_profiles_and_the_cost_ends() {
    let api = Api::new().await;
    let fx = &api.fx;
    let s = up_burst(&api, "burst-1", 1).await;
    open_for_use(&api, &s, "burst-1").await;
    age(fx, s.id, HOUR).await;
    work(fx, "burst-1", kept()).await;
    work(fx, "burst-1", historical()).await;

    let blocked = destroy(&api, s.id, "provider").await;
    assert_eq!(blocked.status, 409, "{}", blocked.body);
    assert_eq!(blocked.reason(), "server_in_use");
    assert_eq!(blocked.body["check"]["allowed"], false);
    let c = check(&api, "sess-admin", s.id).await;
    assert_eq!(c.body["purgeable"], 1, "{}", c.body);
    assert_eq!(state_of(fx, "burst-1").await.0, "running");

    let p = purge(&api, s.id).await;
    assert_eq!(p.status, 200, "{}", p.body);
    release_all(fx, "burst-1").await;
    age(fx, s.id, HOUR).await;
    let r = destroy(&api, s.id, "provider").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "destroyed");
    let ended = billing_ended(fx, s.id).await.unwrap();
    assert_eq!(ended - created_at(fx, s.id).await, 2 * HOUR);
    near(
        r.body["usage"]["cost_so_far"].as_f64().unwrap(),
        PRICE * 2.0,
    );
    assert_eq!(r.body["usage"]["cost_state"], "final");
    assert!(fx.cloud.servers().is_empty());

    // The profile is retired and still listed; the history keeps its name.
    assert!(retired(fx, "burst-1").await);
    let one = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runners/{name}",
            "/api/v1/admin/runners/burst-1",
            &[],
            None,
        )
        .await;
    assert_eq!(one.status, 200, "{}", one.body);
    assert!(one.body["retired_at"].is_string(), "{}", one.body);
    assert_eq!(one.body["server"]["burst"], true, "{}", one.body);
    let list = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runners",
            "/api/v1/admin/runners",
            &[],
            None,
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert!(list.body.to_string().contains("burst-1"), "{}", list.body);

    // The figure stops where the server ended.
    fx.advance(7 * DAY);
    tick(fx).await;
    let u = usage(&api, s.id).await;
    near(u["cost_so_far"].as_f64().unwrap(), PRICE * 2.0);
    assert_eq!(u["cost_state"], "final");
}

#[tokio::test]
async fn another_admin_cannot_remove_a_temporary_server_made_with_someones_own_account() {
    let api = Api::new().await;
    let fx = &api.fx;
    let dana = fx.cloud.add(user_connection("Dana's own account", user(4)));
    let mut body = burst(&api, "burst-1");
    body["connection"] = json!(dana.as_uuid());
    let created = create(&api, body).await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.body["burst"], true);
    let id: Uuid = created.body["id"].as_str().unwrap().parse().unwrap();

    let r = destroy_as(&api, "sess-admin-2", id, "provider").await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.reason(), "cloud_connection_not_yours");
    assert_eq!(state_of(fx, "burst-1").await.0, "creating");
    assert!(fx.cloud.calls_of("destroy").is_empty());
    tick(fx).await;
    assert!(fx.cloud.calls_of("destroy").is_empty());

    // She may say she deletes it herself: released, with an "at least" figure.
    age(fx, id, HOUR).await;
    let r = destroy_as(&api, "sess-admin-2", id, "manual").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["state"], "released");
    assert_eq!(r.body["usage"]["cost_state"], "at_least");
}

#[tokio::test]
async fn the_profile_of_a_temporary_server_is_a_choice_like_a_permanent_ones() {
    let api = Api::new().await;
    let fx = &api.fx;
    let temp = up_burst(&api, "burst-1", 1).await;
    open_for_use(&api, &temp, "burst-1").await;
    fx.live("burst-1").await;
    let perm = bare_permanent(&api, "perm-1", 2).await;
    open_for_use(&api, &perm, "perm-1").await;
    fx.live("perm-1").await;

    let options = fx.service.options(&fx.cx(member(1))).await.unwrap();
    let mut names: Vec<&str> = options.runners.iter().map(|r| r.name.as_str()).collect();
    names.sort_unstable();
    assert!(names.contains(&"burst-1"), "{names:?}");
    assert!(names.contains(&"perm-1"), "{names:?}");
    let of = |n: &str| options.runners.iter().find(|r| r.name == n).unwrap();
    assert_eq!(of("burst-1").state, of("perm-1").state);
    assert_eq!(of("burst-1").kind, of("perm-1").kind);
    // A thread starts on it.
    let thread = fx
        .service
        .create(
            &fx.cx(member(1)),
            input(json!({"goal": "fictional work", "runner": "burst-1"})),
        )
        .await
        .unwrap();
    assert!(!thread.summary.key.is_empty());
}

/// A permanent server whose machine claimed its token, the job run.
async fn bare_permanent(api: &Api, name: &str, n: u32) -> Up {
    let id = bare(api, name).await;
    claim(api, id, name, n).await
}
