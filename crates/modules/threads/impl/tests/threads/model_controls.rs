//! Model, effort, fast mode and Approve for me (threads-composer TC4, ADR-0052 amendment
//! 2026-12-04): create and patch checks, the capability gate, the `set_model` driver command,
//! the binding, the options and the start gate.

use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads_api::internal::{
    CAPABILITY_MODEL_CONTROLS_V1, CAPABILITY_RELAY_MODEL_CONTROLS_V1, DriverCommandBody,
    DriverCommandsQuery, MachineInfo, StateReport, Transition,
};
use wrapt_threads_api::{SandboxState, ThreadsError};

use super::loop_runs::{spec, start as start_loop};
use super::stream::{batch, ev, live};
use super::support::http::{Api, Reply};
use super::support::*;

const OPUS: &str = "claude-opus-5-5";
const SONNET: &str = "claude-sonnet-5-5";
const UNSUPPORTED: &str = "this machine image cannot run the thread's model settings (effort, fast mode or Approve for me); rebuild the thread image (it needs the model_controls_v1 capability)";
const BOTH: [&str; 2] = [
    CAPABILITY_MODEL_CONTROLS_V1,
    CAPABILITY_RELAY_MODEL_CONTROLS_V1,
];

async fn create(api: &Api, body: Value) -> Reply {
    api.create("tok-ann", &[], body).await
}

async fn patch(api: &Api, key: &str, body: Value) -> Reply {
    let version = api.get("tok-ann", key).await.body["version"].clone();
    api.patch(
        "tok-ann",
        key,
        &[("If-Match", &format!("\"{version}\""))],
        body,
    )
    .await
}

fn pointer(r: &Reply) -> String {
    r.body["errors"][0]["pointer"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

async fn announce(fx: &Fx, key: &str, capabilities: &[&str]) {
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET machine = '{}'::jsonb WHERE thread_id = $1",
            json!({"capabilities": capabilities})
        ),
        key,
    )
    .await;
}

async fn commands(fx: &Fx, kind: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('generation', generation, 'payload', payload)
         FROM threads.driver_command WHERE kind = $1 ORDER BY seq",
    )
    .bind(kind)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn effort_and_fast_round_trip_in_the_detail_and_the_binding() {
    let api = Api::new().await;
    let r = create(
        &api,
        json!({"goal": "a", "model": OPUS, "effort": "high", "fast": true}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(
        (r.body["effort"].as_str(), r.body["fast"].as_bool()),
        (Some("high"), Some(true))
    );
    let got = api.get("tok-ann", "TH-1").await;
    assert_eq!(got.body["effort"], "high");
    assert_eq!(got.body["fast"], true);
    assert_eq!(got.body["model_controls"], true, "no machine record yet");
    let binding = sandbox::binding(&api.fx.deps, "th-1").await.unwrap();
    assert_eq!(
        binding.effort.map(wrapt_threads_api::Effort::as_str),
        Some("high")
    );
    assert!(binding.fast);

    let plain = create(&api, json!({"goal": "b"})).await;
    assert_eq!(plain.status, 201, "{}", plain.body);
    assert!(plain.body["effort"].is_null());
    assert_eq!(plain.body["fast"], false);
    let binding = sandbox::binding(&api.fx.deps, "th-2").await.unwrap();
    assert!(binding.effort.is_none() && !binding.fast);
}

#[tokio::test]
async fn create_refuses_settings_the_model_or_agent_lacks() {
    let api = Api::new().await;
    let r = create(&api, json!({"goal": "a", "model": SONNET, "fast": true})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/fast"),
        "{}",
        r.body
    );
    let r = create(
        &api,
        json!({"goal": "a", "model": OPUS, "fast": true, "autonomy": "auto"}),
    )
    .await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/fast"),
        "{}",
        r.body
    );
    api.fx.set("threads.codex_enabled", json!(true)).await;
    let r = create(
        &api,
        json!({"goal": "a", "agent": "codex", "autonomy": "auto"}),
    )
    .await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/autonomy"),
        "{}",
        r.body
    );
    let ok = create(&api, json!({"goal": "a", "autonomy": "auto"})).await;
    assert_eq!(ok.status, 201, "{}", ok.body);
    assert_eq!(ok.body["autonomy"], "auto");
    assert_eq!(api.fx.thread_count().await, 1);
}

#[tokio::test]
async fn a_loop_run_refuses_auto_and_model_changes() {
    let api = Api::new().await;
    let key = start_loop(&api.fx, spec("L-6/run-42")).await;
    let r = patch(&api, &key, json!({"autonomy": "auto"})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/autonomy"),
        "{}",
        r.body
    );
    let r = patch(&api, &key, json!({"model": SONNET})).await;
    assert_eq!(r.status, 409, "{}", r.body);
}

#[tokio::test]
async fn a_model_change_on_a_live_thread_queues_set_model_once() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(&api.fx, &key, &BOTH).await;
    let version = api.get("tok-ann", &key).await.body["version"].clone();
    let r = api
        .patch(
            "tok-ann",
            &key,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"model": SONNET, "effort": "max"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        (r.body["model"].as_str(), r.body["effort"].as_str()),
        (Some(SONNET), Some("max"))
    );
    assert_eq!(r.body["model_controls"], true);
    let cmds = commands(&api.fx, "set_model").await;
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0]["generation"], 1);
    assert_eq!(
        cmds[0]["payload"],
        json!({"model": SONNET, "effort": "max", "fast": false})
    );
    let updated = api.fx.events("threads.thread.updated").await;
    let payload: Value = sqlx::Row::get(updated.last().unwrap(), "payload");
    let text = payload.to_string();
    assert!(
        text.contains("\"model\"") && text.contains("\"effort\""),
        "{text}"
    );
    // A stale If-Match is a version conflict.
    let stale = api
        .patch(
            "tok-ann",
            &key,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"effort": "low"}),
        )
        .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    assert_eq!(commands(&api.fx, "set_model").await.len(), 1);
}

/// `"effort": null` clears the chosen effort (ADR-0004 merge patch), and the driver
/// is told to drop the earlier level: Claude Code reports no default effort, so the command
/// carries none, which a driver with `effort_default_v1` takes as the model's own (OS5b-1, review
/// M1).
#[tokio::test]
async fn a_null_effort_returns_to_the_models_default() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(
        &api.fx,
        &key,
        &[
            CAPABILITY_MODEL_CONTROLS_V1,
            CAPABILITY_RELAY_MODEL_CONTROLS_V1,
            wrapt_threads_api::internal::CAPABILITY_EFFORT_DEFAULT_V1,
        ],
    )
    .await;
    let r = patch(&api, &key, json!({"model": SONNET, "effort": "max"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = patch(&api, &key, json!({"effort": null})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(r.body["effort"].is_null(), "{}", r.body);
    assert!(api.get("tok-ann", &key).await.body["effort"].is_null());
    let cmds = commands(&api.fx, "set_model").await;
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[1]["payload"], json!({"model": SONNET, "fast": false}));
    // Omitting the effort keeps it.
    let r = patch(&api, &key, json!({"effort": "low"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = patch(&api, &key, json!({"title": "Renamed"})).await;
    assert_eq!(r.body["effort"], "low", "{}", r.body);
}

#[tokio::test]
async fn a_finished_thread_refuses_model_changes() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    api.fx
        .exec(
            "UPDATE threads.thread SET status = 'done' WHERE id = $1",
            &key,
        )
        .await;
    let r = patch(&api, &key, json!({"effort": "low"})).await;
    assert_eq!(r.status, 409, "{}", r.body);
}

#[tokio::test]
async fn an_outdated_machine_refuses_model_controls() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(&api.fx, &key, &[]).await;
    let r = patch(&api, &key, json!({"model": SONNET})).await;
    assert_eq!(
        (r.status, r.reason()),
        (409, "guest_outdated"),
        "{}",
        r.body
    );
    let r = patch(&api, &key, json!({"autonomy": "auto"})).await;
    assert_eq!(
        (r.status, r.reason()),
        (409, "guest_outdated"),
        "{}",
        r.body
    );
    announce(&api.fx, &key, &[CAPABILITY_MODEL_CONTROLS_V1]).await;
    let r = patch(&api, &key, json!({"effort": "low"})).await;
    assert_eq!(
        (r.status, r.reason()),
        (409, "guest_outdated"),
        "{}",
        r.body
    );
    assert_eq!(api.get("tok-ann", &key).await.body["model_controls"], false);
    // A change that is not a model control still goes through.
    let r = patch(&api, &key, json!({"title": "Renamed"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(commands(&api.fx, "set_model").await.is_empty());
}

#[tokio::test]
async fn leaving_opus_turns_fast_off_and_the_resulting_settings_are_checked() {
    let api = Api::new().await;
    let r = create(&api, json!({"goal": "a", "model": OPUS, "fast": true})).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = patch(&api, "TH-1", json!({"model": SONNET})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["fast"], false);
    let r = patch(&api, "TH-1", json!({"fast": true})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/fast"),
        "{}",
        r.body
    );
    let r = patch(&api, "TH-1", json!({"model": "claude-bogus"})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/model"),
        "{}",
        r.body
    );
    // Fast with auto, from either side.
    let r = patch(&api, "TH-1", json!({"model": OPUS, "fast": true})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = patch(&api, "TH-1", json!({"autonomy": "auto"})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/autonomy"),
        "{}",
        r.body
    );
    let r = create(
        &api,
        json!({"goal": "b", "model": OPUS, "autonomy": "auto"}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = patch(&api, "TH-2", json!({"fast": true})).await;
    assert_eq!(
        (r.status, pointer(&r).as_str()),
        (422, "/fast"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn options_keep_the_model_ids_and_add_the_model_options() {
    let api = Api::new().await;
    let r = api
        .call(
            "tok-ann",
            "GET",
            &format!("{}/options", super::support::http::THREADS),
            &format!("{}/options", super::support::http::THREADS),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let agents = r.body["agents"].as_array().unwrap();
    // The models are the pinned agents' own listings (OS5b-1): each agent's default first here.
    let ids = |a: &serde_json::Value| -> Vec<String> {
        a["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.as_str().unwrap().to_owned())
            .collect()
    };
    assert!(ids(&agents[0]).iter().any(|m| m == OPUS));
    assert!(ids(&agents[0]).iter().any(|m| m == SONNET));
    assert_eq!(agents[0]["default_model"], OPUS);
    assert!(ids(&agents[1]).iter().any(|m| m == "gpt-6.1-sol"));
    assert_eq!(agents[1]["default_model"], "gpt-6.1-sol");
    let option = |a: &serde_json::Value, id: &str| {
        a["model_options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == id)
            .cloned()
            .unwrap()
    };
    let opus = option(&agents[0], OPUS);
    assert_eq!(opus["fast"], true);
    assert_eq!(opus["plan_mode"], true);
    for key in ["label", "efforts", "default_effort", "context_window"] {
        assert!(opus.get(key).is_some(), "{key}: {opus}");
    }
    assert_eq!(option(&agents[0], SONNET)["fast"], false);
    assert_eq!(agents[0]["autonomy"], json!(["autonomous", "ask", "auto"]));
    assert_eq!(agents[1]["autonomy"], json!(["autonomous"]));
}

async fn ready(api: &Api, sandbox_id: &str, capabilities: &[&str]) {
    let mut r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    r.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: Some("registry.example/wrapt-thread:stable".to_owned()),
        limits: None,
        zone: None,
        started_at: None,
        wrapt: None,
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
    });
    sandbox::report_state(&api.fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn status_detail(api: &Api, number: i64) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_detail FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_guest_without_model_controls_fails_the_start_of_a_thread_that_needs_them() {
    let api = Api::new().await;
    create(&api, json!({"goal": "a", "effort": "high"})).await;
    create(&api, json!({"goal": "b", "effort": "high"})).await;
    create(&api, json!({"goal": "c"})).await;
    ready(&api, "th-1", &[]).await;
    let (status, detail) = status_detail(&api, 1).await;
    assert_eq!(status, "failed");
    assert_eq!(detail.as_deref(), Some(UNSUPPORTED));
    ready(&api, "th-2", &[CAPABILITY_MODEL_CONTROLS_V1]).await;
    assert_eq!(status_detail(&api, 2).await.0, "provisioning");
    // Nothing asked for: an old guest is fine.
    ready(&api, "th-3", &[]).await;
    assert_eq!(status_detail(&api, 3).await.0, "provisioning");
}

async fn create_on(fx: &Fx, body: Value) -> Result<wrapt_threads_api::Thread, ThreadsError> {
    fx.service.create(&fx.cx(member(1)), input(body)).await
}

fn invalid_pointers(e: &ThreadsError) -> Vec<String> {
    match e {
        ThreadsError::Invalid(errors) => errors.iter().map(|f| f.pointer.clone()).collect(),
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn a_runner_whose_newest_guest_lacks_model_controls_refuses_them_at_create() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.announce("lima", "k8s", "k8s:fx/lima", "unprivileged")
        .await;
    fx.announce("fresh", "k8s", "k8s:fx/fresh", "unprivileged")
        .await;
    // An older guest on lima announced capabilities, but not model_controls_v1.
    let old = create_on(fx, json!({"goal": "old", "runner": "lima"}))
        .await
        .unwrap();
    ready(&api, &old.summary.key.to_lowercase(), &["skills_v1"]).await;
    for (body, at) in [
        (json!({"autonomy": "auto"}), "/autonomy"),
        (json!({"effort": "high"}), "/effort"),
        (json!({"fast": true}), "/fast"),
    ] {
        let mut body = body;
        body["goal"] = "x".into();
        body["runner"] = "lima".into();
        let e = create_on(fx, body.clone()).await.unwrap_err();
        assert_eq!(invalid_pointers(&e), [at], "{body}");
    }
    // Plain settings still start there, and a runner no guest reported on accepts them.
    create_on(fx, json!({"goal": "plain", "runner": "lima"}))
        .await
        .unwrap();
    create_on(fx, json!({"goal": "x", "runner": "fresh", "effort": "max"}))
        .await
        .unwrap();
    // Once lima's newest guest announces the capability, it accepts them too.
    fx.advance(10);
    let new = create_on(fx, json!({"goal": "new", "runner": "lima"}))
        .await
        .unwrap();
    ready(
        &api,
        &new.summary.key.to_lowercase(),
        &["skills_v1", CAPABILITY_MODEL_CONTROLS_V1],
    )
    .await;
    create_on(
        fx,
        json!({"goal": "x", "runner": "lima", "autonomy": "auto", "effort": "high"}),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_runner_no_guest_reported_on_lists_model_controls() {
    let api = Api::new().await;
    api.fx
        .announce("fresh", "k8s", "k8s:fx/fresh", "unprivileged")
        .await;
    sqlx::query("UPDATE threads.runner_profile SET enabled = true WHERE name = 'fresh'")
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    let r = api
        .call(
            "tok-ann",
            "GET",
            &format!("{}/options", super::support::http::THREADS),
            &format!("{}/options", super::support::http::THREADS),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let fresh = r.body["runners"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["name"] == "fresh")
        .unwrap_or_else(|| panic!("fresh listed: {}", r.body))
        .clone();
    assert!(
        fresh["guest_capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(CAPABILITY_MODEL_CONTROLS_V1)),
        "{fresh}"
    );
}

/// A setting the agent refused is taken back from the driver's report, so the thread
/// shows what is in force, and the chat says why.
#[tokio::test]
async fn a_refused_approve_for_me_returns_the_thread_to_the_mode_in_force() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(&api.fx, &key, &BOTH).await;
    let r = patch(&api, &key, json!({"autonomy": "auto"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let before = api.fx.events("threads.thread.updated").await.len();
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "system",
                json!({"code": "permission.refused", "text": "Approve for me is not available in this session; Full access stays on.", "mode": "autonomous"}),
            )],
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        api.get("tok-ann", &key).await.body["autonomy"],
        "autonomous"
    );
    let updated = api.fx.events("threads.thread.updated").await;
    assert_eq!(updated.len(), before + 1);
    let payload: Value = sqlx::Row::get(updated.last().unwrap(), "payload");
    assert_eq!(
        payload["changes"]["autonomy"]["to"], "autonomous",
        "{payload}"
    );
    // Only Approve for me can be refused: a report never moves a thread off another mode.
    sandbox::ingest(
        &api.fx.deps,
        "th-1",
        &batch(
            1,
            vec![ev(
                "system",
                json!({"code": "permission.refused", "text": "x", "mode": "ask"}),
            )],
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        api.get("tok-ann", &key).await.body["autonomy"],
        "autonomous"
    );
}

#[tokio::test]
async fn refused_model_settings_return_the_thread_to_the_settings_in_force() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    announce(&api.fx, &key, &BOTH).await;
    let r = patch(&api, &key, json!({"model": SONNET, "effort": "max"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let refused = |data: Value| {
        let fx = &api.fx;
        async move {
            sandbox::ingest(&fx.deps, "th-1", &batch(1, vec![ev("system", data)]))
                .await
                .unwrap();
        }
    };
    refused(json!({"code": "model.refused", "text": "x", "model": OPUS, "effort": "high", "fast": false})).await;
    let t = api.get("tok-ann", &key).await.body;
    assert_eq!(
        (
            t["model"].as_str(),
            t["effort"].as_str(),
            t["fast"].as_bool()
        ),
        (Some(OPUS), Some("high"), Some(false)),
        "{t}"
    );
    // A report the model table does not allow is ignored.
    refused(
        json!({"code": "model.refused", "text": "x", "model": "fictional-model", "fast": false}),
    )
    .await;
    refused(json!({"code": "model.refused", "text": "x", "model": SONNET, "fast": true})).await;
    let t = api.get("tok-ann", &key).await.body;
    assert_eq!(t["model"], OPUS, "{t}");
    // No effort in the report: the model's default is in force.
    refused(json!({"code": "model.refused", "text": "x", "model": OPUS, "fast": false})).await;
    assert!(api.get("tok-ann", &key).await.body["effort"].is_null());
}

async fn machine_without_list(fx: &Fx, key: &str, state: &str) {
    fx.exec(
        &format!(
            "UPDATE threads.sandbox SET machine = '{{\"vm\": \"vm-example\"}}'::jsonb, state = '{state}'
             WHERE thread_id = $1"
        ),
        key,
    )
    .await;
}

/// The control plane stores a machine record without a capabilities list at claim and
/// attach; until the guest has announced, the thread is not outdated. A ready machine with no list
/// comes from an older control plane, which is.
#[tokio::test]
async fn a_machine_that_has_not_announced_yet_is_not_outdated() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    machine_without_list(&api.fx, &key, "booting").await;
    assert_eq!(api.get("tok-ann", &key).await.body["model_controls"], true);
    let r = patch(&api, &key, json!({"effort": "high"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    machine_without_list(&api.fx, &key, "ready").await;
    assert_eq!(api.get("tok-ann", &key).await.body["model_controls"], false);
    let r = patch(&api, &key, json!({"effort": "low"})).await;
    assert_eq!(
        (r.status, r.reason()),
        (409, "guest_outdated"),
        "{}",
        r.body
    );
}

/// A model control queued before the machine announced is never delivered to a
/// sandbox that turns out not to declare both capabilities; it is acknowledged as skipped.
#[tokio::test]
async fn model_controls_queued_before_the_announcement_reach_only_a_sandbox_that_declares_both() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    machine_without_list(&api.fx, &key, "booting").await;
    let r = patch(&api, &key, json!({"model": SONNET})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = patch(&api, &key, json!({"autonomy": "auto"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(commands(&api.fx, "set_model").await.len(), 1);
    // The guest announces model_controls_v1, but the control plane is older (no relay marker).
    api.fx
        .exec(
            &format!(
                "UPDATE threads.sandbox SET machine = '{}'::jsonb, state = 'ready' WHERE thread_id = $1",
                json!({"capabilities": [CAPABILITY_MODEL_CONTROLS_V1]})
            ),
            &key,
        )
        .await;
    let polled = sandbox::driver_commands(
        &api.fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap();
    assert!(
        !polled.commands.iter().any(|c| matches!(
            c.body,
            DriverCommandBody::SetModel { .. } | DriverCommandBody::SetPermissionMode { .. }
        )),
        "{polled:?}"
    );
    let skipped: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM threads.driver_command
         WHERE kind IN ('set_model', 'set_permission_mode') AND outcome = 'skipped'
           AND acked_at IS NOT NULL",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(skipped, 2);
}

#[tokio::test]
async fn model_controls_are_delivered_to_a_sandbox_that_declares_both() {
    let api = Api::new().await;
    let key = live(&api.fx).await;
    machine_without_list(&api.fx, &key, "booting").await;
    let r = patch(&api, &key, json!({"model": SONNET})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    api.fx
        .exec(
            &format!(
                "UPDATE threads.sandbox SET machine = '{}'::jsonb, state = 'ready' WHERE thread_id = $1",
                json!({"capabilities": BOTH})
            ),
            &key,
        )
        .await;
    let polled = sandbox::driver_commands(
        &api.fx.deps,
        "th-1",
        &DriverCommandsQuery {
            generation: 1,
            after: 0,
            wait: None,
        },
    )
    .await
    .unwrap();
    assert!(
        polled
            .commands
            .iter()
            .any(|c| matches!(c.body, DriverCommandBody::SetModel { .. })),
        "{polled:?}"
    );
}
