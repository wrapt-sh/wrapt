//! A paired runner after a restart: its machine says that the former controller has ended, and the
//! lease need not be waited out for [`MAX_OPERATION`] too (ADR-0117 section 5). And what people see
//! while a runner waits: that it starts, never that it is online.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_runner_link::StreamKind;
use wrapt_threads::LateThreads;
use wrapt_threads::runner::link::LinkCaller;
use wrapt_threads::runner::{MAX_OPERATION, TTL};
use wrapt_threads_api::{QueueReason, RunnerHealth, RunnerProfile, RunnerState, ThreadStatus};

use super::runner_pairing::meta;
use super::runner_pairing_guard::{
    Pairing, call_as, call_over, confirm, confirmed, enable, paired_with, proof,
};
use super::support::http::Api;
use super::support::*;

const OLD: &str = "cp-old";
const NEW: &str = "cp-new";
const TTL_S: i64 = TTL.as_secs().cast_signed();
const MAX_S: i64 = MAX_OPERATION.as_secs().cast_signed();

/// A poll of the controller `owner` of `p`'s machine: the epoch it serves with, or the refusal.
async fn poll(fx: &Fx, p: &Pairing, owner: &str) -> Result<u64, String> {
    let uri = format!("/sandbox/commands?runner={}&owner={owner}", p.profile);
    let signed = proof(fx, p.key(), "GET", &uri);
    let (status, body) = call_as(fx, p, "GET", &uri, None, Some(signed)).await;
    match status {
        200 => Ok(body["epochs"][&p.profile].as_u64().unwrap()),
        204 => Ok(0),
        _ => Err(body["code"].as_str().unwrap_or_default().to_owned()),
    }
}

/// `:release` over the link of `p`, from the process `NEW` that took the lock `locked_for` seconds
/// ago and found the record of `ended`.
async fn release(fx: &Fx, p: &Pairing, ended: &[&str], locked_for: i64) -> (u16, Value) {
    release_of(fx, p, &p.profile, Some(p.id), ended, locked_for).await
}

async fn release_of(
    fx: &Fx,
    p: &Pairing,
    profile: &str,
    link: Option<Uuid>,
    ended: &[&str],
    locked_for: i64,
) -> (u16, Value) {
    let locked_at = plus(fx.now(), -locked_for);
    let (status, mut answer) = release_at(fx, p, profile, link, ended, Some(locked_at)).await;
    if status == 200 {
        let now = answer.as_object_mut().unwrap().remove("now");
        assert_eq!(now, Some(json!(fx.now())));
    }
    (status, answer)
}

async fn release_at(
    fx: &Fx,
    p: &Pairing,
    profile: &str,
    link: Option<Uuid>,
    ended: &[&str],
    locked_at: Option<Timestamp>,
) -> (u16, Value) {
    let uri = format!("/sandbox/runners/{profile}:release");
    let mut body = json!({"incarnation": NEW, "ended": ended});
    if let Some(locked_at) = locked_at {
        body["locked_at"] = json!(locked_at);
    }
    let link = link.map(|pairing| LinkCaller {
        pairing,
        kind: StreamKind::Control,
    });
    let signed = proof(fx, p.key(), "POST", &uri);
    call_over(fx, p, link, "POST", &uri, Some(body), Some(signed)).await
}

fn not_released() -> (u16, Value) {
    (200, json!({"released": false}))
}

/// A confirmed runner whose controller `OLD` has just renewed its lease, open for threads.
async fn served(api: &Api) -> Pairing {
    let p = confirmed(api).await;
    let r = enable(api, &p.profile, json!({"acknowledge": true})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(poll(&api.fx, &p, OLD).await, Ok(1));
    p
}

async fn shown(fx: &Fx, name: &str) -> RunnerProfile {
    let late = LateThreads::new();
    late.set(fx.deps.clone());
    let runners = late.runner_admin().unwrap();
    let all = runners.list_runners(&fx.admin_cx()).await.unwrap().items;
    all.into_iter().find(|p| p.name == name).unwrap()
}

#[tokio::test]
async fn the_lease_goes_to_the_new_controller_as_soon_as_it_has_run_out() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;

    // The computer restarts: the new process takes the lock 20 s after the last renewal.
    fx.advance(25);
    assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));
    let left = (TTL_S - 25) * 1_000;
    assert_eq!(
        release(fx, &p, &[OLD], 5).await,
        (200, json!({"released": false, "wait_ms": left}))
    );
    assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));

    fx.advance(TTL_S - 26);
    assert_eq!(
        release(fx, &p, &[OLD], TTL_S - 21).await,
        (200, json!({"released": false, "wait_ms": 1_000}))
    );
    fx.advance(1);
    assert_eq!(
        release(fx, &p, &[OLD], TTL_S - 20).await,
        (200, json!({"released": true}))
    );
    // The usual take-over, with a new epoch: whatever the former one still sends is stale.
    assert_eq!(poll(fx, &p, NEW).await, Ok(2));
    assert_eq!(poll(fx, &p, OLD).await, Err("runner_owned".to_owned()));
}

#[tokio::test]
async fn an_original_that_goes_on_renewing_keeps_its_lease() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;

    // A copy of the running machine starts its service again: the same key, folder and boot. It
    // takes the lock of its own copy and sees no open call of `OLD`, which works on.
    fx.advance(10);
    let locked = fx.now();
    let locked_for = || {
        fx.now()
            .as_jiff()
            .duration_since(locked.as_jiff())
            .as_secs()
    };
    fx.advance(20);
    assert_eq!(poll(fx, &p, OLD).await, Ok(0));
    fx.advance(1);
    assert_eq!(release(fx, &p, &[OLD], locked_for()).await, not_released());

    // The original loses Wrapt and may still work: its whole protection stays.
    fx.advance(TTL_S);
    assert_eq!(release(fx, &p, &[OLD], locked_for()).await, not_released());
    fx.advance(MAX_S - 2);
    assert_eq!(release(fx, &p, &[OLD], locked_for()).await, not_released());
    assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));
    fx.advance(1);
    assert_eq!(poll(fx, &p, NEW).await, Ok(2));
}

/// A copy of a running machine takes its lock, and the original renews once more or not at all.
/// Each request and each answer of the copy takes 300 ms.
async fn released_over_a_slow_line(renews: bool) -> bool {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    fx.advance(10);
    let locked = fx.now();
    let ask = async |locked_at: Option<Timestamp>| {
        fx.advance_ms(300);
        let (_, answer) = release_at(fx, &p, &p.profile, Some(p.id), &[OLD], locked_at).await;
        fx.advance_ms(300);
        answer
    };
    fx.advance_ms(100);
    if renews {
        assert_eq!(poll(fx, &p, OLD).await, Ok(0));
    }
    let answer = ask(None).await;
    assert_eq!(answer["released"], json!(false), "only the clock was asked");
    // What the machine makes of it (`CallRecord::core_says`).
    let now: Timestamp = answer["now"].as_str().unwrap().parse().unwrap();
    let held = fx.now().as_jiff().duration_since(locked.as_jiff());
    let locked_at = Timestamp::from_jiff(now.as_jiff() - held);

    fx.advance(TTL_S + 1);
    ask(Some(locked_at)).await["released"] == json!(true)
}

#[tokio::test]
async fn a_request_that_takes_long_hides_no_renewal() {
    assert!(!released_over_a_slow_line(true).await);
    assert!(released_over_a_slow_line(false).await);
}

#[tokio::test]
async fn only_the_lease_of_an_owner_the_machine_names_is_released() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    assert_eq!(release(fx, &p, &[OLD], 0).await, not_released(), "no lease");
    assert_eq!(poll(fx, &p, OLD).await, Ok(1));
    fx.advance(TTL_S + 1);
    for ended in [&[][..], &["cp-older"], &[NEW]] {
        assert_eq!(release(fx, &p, ended, 30).await, not_released());
    }
    assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));
    let (_, answer) = release(fx, &p, &["cp-older", OLD], 30).await;
    assert_eq!(answer, json!({"released": true}));
    // A second time there is nothing left to release, and the new owner names itself in vain.
    assert_eq!(poll(fx, &p, NEW).await, Ok(2));
    assert_eq!(release(fx, &p, &[OLD, NEW], 30).await, not_released());
    assert_eq!(poll(fx, &p, NEW).await, Ok(0));
}

#[tokio::test]
async fn only_the_paired_machine_over_its_own_link_can_speak_for_the_lease() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    let mut other = meta();
    other.hostname = "build-2.example".to_owned();
    other.backend_identity = "docker:another-fictional".to_owned();
    let q = paired_with(&api, other, json!({})).await;
    let r = confirm(&api, "sess-admin", q.id, &q.fingerprint()).await;
    assert_eq!(r.status, 200, "{}", r.body);
    fx.advance(TTL_S + 1);

    // The token and the key alone, as somebody with a copy of them has them.
    let (status, body) = release_of(fx, &p, &p.profile, None, &[OLD], 30).await;
    assert_eq!((status, &body["code"]), (403, &json!("forbidden")));
    // Over the link of another machine.
    let (status, _) = release_of(fx, &p, &p.profile, Some(q.id), &[OLD], 30).await;
    assert_eq!(status, 404);
    // Another paired machine, over its own link.
    let (status, body) = release_of(fx, &q, &p.profile, Some(q.id), &[OLD], 30).await;
    assert_eq!((status, &body["code"]), (403, &json!("runner_not_bound")));
    // With another key than the confirmed one.
    let uri = format!("/sandbox/runners/{}:release", p.profile);
    let link = Some(LinkCaller {
        pairing: p.id,
        kind: StreamKind::Control,
    });
    let body = json!({"incarnation": NEW, "ended": [OLD], "locked_at": plus(fx.now(), -30)});
    let signed = proof(fx, q.key(), "POST", &uri);
    let (status, body) = call_over(fx, &p, link, "POST", &uri, Some(body), Some(signed)).await;
    assert_eq!((status, &body["code"]), (403, &json!("runner_key_changed")));

    assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));
    assert_eq!(release(fx, &p, &[OLD], 30).await.1["released"], true);
}

#[tokio::test]
async fn a_docker_that_outlives_the_runners_computer_keeps_the_long_wait() {
    for (n, host) in [
        "unix:///home/sam/.lima/threads/sock/docker.sock",
        "tcp://203.0.113.9:2376",
    ]
    .into_iter()
    .enumerate()
    {
        let api = Api::new().await;
        let fx = &api.fx;
        let mut elsewhere = meta();
        elsewhere.docker_host = host.to_owned();
        let p = paired_with(&api, elsewhere, json!({})).await;
        let r = confirm(&api, "sess-admin", p.id, &p.fingerprint()).await;
        assert_eq!(r.status, 200, "{n}: {}", r.body);
        assert_eq!(poll(fx, &p, OLD).await, Ok(1));
        fx.advance(TTL_S + 1);
        let (status, body) = release(fx, &p, &[OLD], 30).await;
        assert_eq!(
            (status, &body["code"]),
            (403, &json!("forbidden")),
            "{host}"
        );
        assert_eq!(poll(fx, &p, NEW).await, Err("runner_owned".to_owned()));
    }
}

#[tokio::test]
async fn a_runner_that_waits_is_starting_and_never_online() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    let renewed = fx.now();
    let online = shown(fx, &p.profile).await;
    assert_eq!(online.state, Some(RunnerState::Online));
    assert_eq!(online.starting_until, None);

    // The former lease is still alive, and nothing serves.
    fx.advance(25);
    assert!(poll(fx, &p, NEW).await.is_err());
    let waits = shown(fx, &p.profile).await;
    assert_eq!(waits.state, Some(RunnerState::Offline));
    assert_eq!(waits.health, RunnerHealth::Offline);
    assert_eq!(waits.starting_until, Some(plus(renewed, TTL_S + MAX_S)));

    // Its machine showed that the former one has ended.
    release(fx, &p, &[OLD], 5).await;
    assert!(poll(fx, &p, NEW).await.is_err());
    let soon = shown(fx, &p.profile).await;
    assert_eq!(soon.starting_until, Some(plus(renewed, TTL_S)));
    assert_eq!(soon.state, Some(RunnerState::Offline));

    fx.advance(TTL_S);
    release(fx, &p, &[OLD], TTL_S + 5).await;
    assert_eq!(poll(fx, &p, NEW).await, Ok(2));
    let back = shown(fx, &p.profile).await;
    assert_eq!(back.state, Some(RunnerState::Online));
    assert_eq!(back.starting_until, None);
}

#[tokio::test]
async fn a_runner_whose_waiting_process_went_away_is_offline() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    fx.advance(TTL_S + 10);
    assert!(poll(fx, &p, NEW).await.is_err());
    assert!(shown(fx, &p.profile).await.starting_until.is_some());
    // It asks at least once a minute while it lives.
    fx.advance(60);
    assert!(shown(fx, &p.profile).await.starting_until.is_some());
    fx.advance(120);
    let gone = shown(fx, &p.profile).await;
    assert_eq!(gone.state, Some(RunnerState::Offline));
    assert_eq!(gone.starting_until, None);
}

#[tokio::test]
async fn a_second_process_does_not_make_a_served_runner_look_as_if_it_started() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    fx.advance(5);
    assert!(poll(fx, &p, NEW).await.is_err());
    release(fx, &p, &[OLD], 1).await;
    fx.advance(10);
    assert_eq!(poll(fx, &p, OLD).await, Ok(0));
    assert!(poll(fx, &p, NEW).await.is_err());
    let served = shown(fx, &p.profile).await;
    assert_eq!(served.state, Some(RunnerState::Online));
    assert_eq!(served.starting_until, None);

    // The served one goes silent: what the other said about it before no longer holds.
    release(fx, &p, &[OLD], 11).await;
    fx.advance(TTL_S);
    assert!(poll(fx, &p, NEW).await.is_err());
    let waits = shown(fx, &p.profile).await;
    assert_eq!(
        waits.starting_until,
        Some(plus(fx.now(), MAX_S)),
        "the whole protection of the owner that renewed"
    );
}

#[tokio::test]
async fn a_thread_waits_for_a_runner_that_starts_and_says_until_when() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = served(&api).await;
    let renewed = fx.now();
    let until = Some(plus(renewed, TTL_S));
    let cx = fx.cx(member(1));
    let running = fx
        .service
        .create(&cx, input(json!({"goal": "one", "runner": p.profile})))
        .await
        .unwrap();
    assert_ne!(running.summary.status, ThreadStatus::Queued);

    fx.advance(25);
    assert!(poll(fx, &p, NEW).await.is_err());
    release(fx, &p, &[OLD], 5).await;

    let waiting = fx
        .service
        .create(&cx, input(json!({"goal": "two", "runner": p.profile})))
        .await
        .unwrap();
    assert_eq!(waiting.summary.status, ThreadStatus::Queued);
    assert_eq!(waiting.queue_reason, Some(QueueReason::RunnerOffline));
    let runner = waiting.queue_runner.unwrap();
    assert_eq!(runner.state, Some(RunnerState::Offline));
    assert_eq!(runner.starting_until, until);

    // The thread that is there says it too, and so does the list a new thread chooses from.
    let here = fx.service.get(&cx, &running.summary.key).await.unwrap();
    let runner = here.runner.unwrap();
    assert_eq!(runner.state, Some(RunnerState::Offline));
    assert_eq!(runner.starting_until, until);
    let options = fx.service.options(&cx).await.unwrap().runners;
    let option = options.iter().find(|r| r.name == p.profile).unwrap();
    assert_eq!(option.starting_until, until);

    fx.advance(TTL_S);
    release(fx, &p, &[OLD], TTL_S + 5).await;
    assert_eq!(poll(fx, &p, NEW).await, Ok(2));
    wrapt_threads::pool::jobs::dispatch(&fx.deps).await.unwrap();
    let started = fx.service.get(&cx, &waiting.summary.key).await.unwrap();
    assert_eq!(started.summary.status, ThreadStatus::Provisioning);
    assert_eq!(started.runner.unwrap().starting_until, None);
}
