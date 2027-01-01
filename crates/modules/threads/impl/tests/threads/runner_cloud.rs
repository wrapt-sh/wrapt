//! OV4d C1: creating cloud servers from Admin > Runners. The provider is the
//! in-memory `FakeCloud`; the machine is a claim of the token found in the user data the fake
//! received. Destroy, the AWS link and the Helm line are other groups' tests.

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_api::{CallCtx, CloudError, NoCloudServers};
use wrapt_runner_pairing::{MachineKey, PairingToken};
use wrapt_threads::runner::pairing::PairingRuntime;

use super::runner_pairing::{TOKENS, claim_for, count, meta, post_claim};
use super::support::cloud::user_connection;
use super::support::http::{Api, Reply};
use super::support::*;

pub(super) const SERVERS: &str = "/api/v1/admin/runner-servers";
const OPTIONS: &str = "/api/v1/admin/runner-servers/options";
const CHOICES: &str = "/api/v1/admin/runner-servers/digitalocean/choices";
const ONE: &str = "/api/v1/admin/runner-servers/{id}";

pub(super) async fn create_as(api: &Api, session: &str, body: Value, key: Option<&str>) -> Reply {
    let headers: Vec<(&str, &str)> = key.map(|k| ("Idempotency-Key", k)).into_iter().collect();
    api.call_as_session(session, "POST", SERVERS, SERVERS, &headers, Some(body))
        .await
}

pub(super) async fn create(api: &Api, body: Value) -> Reply {
    create_as(api, "sess-admin", body, None).await
}

pub(super) fn request(api: &Api, name: &str) -> Value {
    json!({
        "provider": "digitalocean",
        "connection": api.fx.cloud.org().as_uuid(),
        "name": name,
        "region": "fra1",
        "size": "s-2vcpu-4gb",
    })
}

async fn get(api: &Api, session: &str, template: &str, uri: &str) -> Reply {
    api.call_as_session(session, "GET", template, uri, &[], None)
        .await
}

/// The token in the user data the provider received.
pub(super) fn token_in(user_data: &str) -> PairingToken {
    let start = user_data
        .find("wrpt_pair_")
        .expect("a token in the user data");
    let token: String = user_data[start..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    PairingToken::parse(&token).unwrap()
}

pub(super) async fn state_of(fx: &Fx, name: &str) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT state, provider_ref FROM threads.cloud_server WHERE name = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

pub(super) async fn token_spent(fx: &Fx, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT t.used_at IS NOT NULL FROM threads.runner_pairing_token t
         JOIN threads.cloud_server s ON s.token_id = t.id WHERE s.name = $1",
    )
    .bind(name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// An `Api` over deps the test changed.
async fn api_with(change: impl FnOnce(&mut wrapt_threads::ThreadsDeps)) -> Api {
    let mut fx = Fx::new().await;
    change(&mut fx.deps);
    Api::over(fx).await
}

fn choice<'a>(options: &'a Value, name: &str) -> &'a Value {
    options["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == name)
        .unwrap_or_else(|| panic!("no choice {name} in {options}"))
}

// --- who may ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_member_and_an_agent_are_refused_every_route() {
    let api = Api::new().await;
    let id = Uuid::now_v7();
    let one = format!("{SERVERS}/{id}");
    let choices = format!("{CHOICES}?connection={}", api.fx.cloud.org().as_uuid());
    let routes: Vec<(&str, &str, String, Option<Value>)> = vec![
        ("GET", OPTIONS, OPTIONS.into(), None),
        ("GET", CHOICES, choices, None),
        ("GET", SERVERS, SERVERS.into(), None),
        ("GET", ONE, one, None),
        (
            "POST",
            SERVERS,
            SERVERS.into(),
            Some(request(&api, "cloud-1")),
        ),
    ];
    for (method, template, uri, body) in routes {
        let member = api
            .call_as_session("sess-ann", method, template, &uri, &[], body.clone())
            .await;
        assert_eq!(member.status, 403, "member {method} {uri}: {}", member.body);
        let agent = api
            .call("tok-agent", method, template, &uri, &[], body)
            .await;
        assert_eq!(agent.status, 403, "agent {method} {uri}: {}", agent.body);
    }
    assert!(api.fx.cloud.calls().is_empty());
}

#[tokio::test]
async fn an_admin_without_a_recent_sign_in_cannot_create() {
    let api = Api::new().await;
    let r = create_as(&api, "sess-admin-old", request(&api, "cloud-1"), None).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.code(), "step_up_required");
    assert!(api.fx.cloud.calls_of("create").is_empty());
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
    // Reading needs no step-up.
    let r = get(&api, "sess-admin-old", OPTIONS, OPTIONS).await;
    assert_eq!(r.status, 200, "{}", r.body);
}

// --- the choices -----------------------------------------------------------------------------

#[tokio::test]
async fn with_everything_set_up_the_options_offer_digitalocean_and_the_accounts() {
    let api = Api::new().await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["stable_address"], true);
    let names: Vec<&str> = r.body["choices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["choice"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "machine",
            "digitalocean",
            "aws",
            "other_provider",
            "kubernetes"
        ]
    );
    assert_eq!(choice(&r.body, "machine")["available"], true);
    assert_eq!(choice(&r.body, "digitalocean")["available"], true);
    assert_eq!(choice(&r.body, "other_provider")["available"], true);
    // AWS and Kubernetes need settings the test fixture does not have.
    assert_eq!(choice(&r.body, "aws")["available"], false);
    assert_eq!(choice(&r.body, "aws")["code"], "not_set_up");
    assert_eq!(choice(&r.body, "kubernetes")["available"], false);
    let connections = r.body["digitalocean"]["connections"].as_array().unwrap();
    assert_eq!(connections.len(), 1, "{}", r.body);
    assert_eq!(connections[0]["scope"], "org");
    assert_eq!(
        connections[0]["id"],
        api.fx.cloud.org().as_uuid().to_string()
    );
}

#[tokio::test]
async fn another_admins_own_account_is_not_offered_and_not_usable() {
    let api = Api::new().await;
    let theirs = api
        .fx
        .cloud
        .add(user_connection("Someone's own account", user(5)));
    let mine = api
        .fx
        .cloud
        .add(user_connection("Dana's own account", user(4)));
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    let ids: Vec<String> = r.body["digitalocean"]["connections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_owned())
        .collect();
    assert!(ids.contains(&mine.as_uuid().to_string()), "{ids:?}");
    assert!(!ids.contains(&theirs.as_uuid().to_string()), "{ids:?}");

    let uri = format!("{CHOICES}?connection={}", theirs.as_uuid());
    let r = get(&api, "sess-admin", CHOICES, &uri).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.reason(), "cloud_connection_not_yours");
    let mut body = request(&api, "cloud-1");
    body["connection"] = json!(theirs.as_uuid());
    let r = create(&api, body).await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(r.reason(), "cloud_connection_not_yours");
    assert!(api.fx.cloud.calls_of("create").is_empty());
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
}

#[tokio::test]
async fn the_digitalocean_choices_list_regions_and_sizes_with_prices() {
    let api = Api::new().await;
    let uri = format!("{CHOICES}?connection={}", api.fx.cloud.org().as_uuid());
    let r = get(&api, "sess-admin", CHOICES, &uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["regions"][0]["slug"], "fra1");
    let size = &r.body["sizes"][0];
    assert_eq!(size["slug"], "s-2vcpu-4gb");
    assert_eq!(size["vcpus"], 2);
    assert_eq!(size["price_hourly"], 0.03571);
    assert_eq!(size["price_monthly"], 24.0);
    let r = get(&api, "sess-admin", CHOICES, CHOICES).await;
    assert_eq!(r.status, 422, "the connection is required: {}", r.body);
    let unknown = format!("{CHOICES}?connection={}", Uuid::now_v7());
    let r = get(&api, "sess-admin", CHOICES, &unknown).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "cloud_connection_missing");
}

#[tokio::test]
async fn with_nothing_configured_every_new_choice_is_unavailable_and_create_says_so() {
    let api = api_with(|deps| {
        deps.cloud_servers = Arc::new(NoCloudServers);
        deps.pairing = Arc::new(PairingRuntime::default());
    })
    .await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["stable_address"], false);
    assert!(r.body.get("digitalocean").is_none() || r.body["digitalocean"].is_null());
    for name in ["digitalocean", "aws", "other_provider", "kubernetes"] {
        let c = choice(&r.body, name);
        assert_eq!(c["available"], false, "{name}: {c}");
        assert!(
            c["reason"].as_str().is_some_and(|t| !t.is_empty()),
            "{name}"
        );
        let text = c["reason"].as_str().unwrap().to_lowercase();
        assert!(
            !text.contains("adr") && !text.contains("ov4") && !text.contains("crate"),
            "{text}"
        );
    }
    let r = create(
        &api,
        json!({"provider": "digitalocean", "connection": Uuid::now_v7(), "name": "cloud-1", "region": "fra1", "size": "s-2vcpu-4gb"}),
    )
    .await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "cloud_unavailable");
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
}

/// Settings of a Wrapt on a laptop: no `core_url`, every other input set.
pub(super) fn laptop(deps: &mut wrapt_threads::ThreadsDeps, installer: bool) {
    let mut s = deps.pairing.settings().clone();
    s.core_url = None;
    s.aws_template_url =
        Some("https://wrapt-runner.s3.eu-central-1.amazonaws.com/aws-runner.yaml".to_owned());
    s.aws_installer_url = installer
        .then(|| "https://wrapt-runner.s3.eu-central-1.amazonaws.com/install.sh".to_owned());
    s.runner_image = Some(format!(
        "registry.example/wrapt/wrapt@sha256:{}",
        "c".repeat(64)
    ));
    deps.pairing = Arc::new(PairingRuntime::new(s));
}

#[test]
fn the_join_port_defaults_to_the_pairing_port() {
    let s = wrapt_threads::runner::pairing::PairingSettings::default();
    assert_eq!(s.join_port, wrapt_runner_pairing::DEFAULT_PAIR_PORT);
    assert!(s.aws_installer_url.is_none());
}

#[tokio::test]
async fn on_a_laptop_without_the_link_the_server_choices_name_seat_key() {
    let api = api_with(|deps| laptop(deps, true)).await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    assert_eq!(r.body["stable_address"], false, "{}", r.body);
    for name in ["digitalocean", "aws", "kubernetes"] {
        let c = choice(&r.body, name);
        assert_eq!(c["available"], false, "{name}: {c}");
        assert_eq!(c["code"], "installer_missing", "{name}: {c}");
        assert_eq!(
            c["reason"], "Not set up on this computer: the operator still has to set seat_key.",
            "{name}: {c}"
        );
    }
    let c = choice(&r.body, "other_provider");
    assert_eq!(c["code"], "stable_address_needed", "{c}");
    assert_eq!(c["reason"], "Needs Wrapt on a server with its own address.");
    assert_eq!(choice(&r.body, "machine")["available"], true);
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(r.body.to_string().contains("seat_key"), "{}", r.body);
    assert!(api.fx.cloud.calls_of("create").is_empty());
}

#[tokio::test]
async fn on_a_laptop_with_the_link_the_choices_need_only_their_own_inputs() {
    let mut fx = Fx::new().await;
    laptop(&mut fx.deps, false);
    let world = super::runner_link_hub::World::new().await;
    let _hub = world.hub(&fx, &[1]).await;
    let api = Api::over(fx).await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    assert_eq!(r.body["stable_address"], false, "{}", r.body);
    for name in ["digitalocean", "kubernetes"] {
        let c = choice(&r.body, name);
        assert_eq!(c["available"], true, "{name}: {c}");
    }
    // AWS also needs the operator's copy of the installer.
    let c = choice(&r.body, "aws");
    assert_eq!(c["available"], false, "{c}");
    assert_eq!(c["code"], "installer_missing");
    assert_eq!(
        c["reason"],
        "Not set up on this computer: the operator still has to set aws_installer_url."
    );
    let c = choice(&r.body, "other_provider");
    assert_eq!(c["code"], "stable_address_needed", "{c}");
    assert_eq!(c["reason"], "Needs Wrapt on a server with its own address.");
    world.stop().await;

    // With the installer set AWS is available too; the runner binary missing is named.
    let mut fx = Fx::new().await;
    laptop(&mut fx.deps, true);
    let mut s = fx.deps.pairing.settings().clone();
    s.runner_binary_url = None;
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    let world = super::runner_link_hub::World::new().await;
    let _hub = world.hub(&fx, &[1]).await;
    let api = Api::over(fx).await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    let c = choice(&r.body, "digitalocean");
    assert_eq!(c["available"], false, "{c}");
    assert!(c["reason"].as_str().unwrap().contains("runner_binary_url"));
    assert_eq!(choice(&r.body, "aws")["available"], false);
    assert_eq!(choice(&r.body, "kubernetes")["available"], true);
    world.stop().await;
}

#[tokio::test]
async fn each_choice_names_the_first_setting_it_misses_and_kubernetes_needs_no_installer() {
    // No runner binary or thread image: DigitalOcean, AWS and the other provider say which.
    let api = api_with(|deps| {
        let mut s = deps.pairing.settings().clone();
        s.runner_binary_url = None;
        s.thread_image = None;
        s.aws_template_url =
            Some("https://wrapt-runner.s3.eu-central-1.amazonaws.com/aws-runner.yaml".to_owned());
        deps.pairing = Arc::new(PairingRuntime::new(s));
    })
    .await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    for name in ["digitalocean", "aws", "other_provider"] {
        let c = choice(&r.body, name);
        assert_eq!(c["available"], false, "{name}: {c}");
        assert!(
            c["reason"].as_str().unwrap().contains("runner_binary_url"),
            "{name}: {c}"
        );
    }
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(
        r.body.to_string().contains("runner_binary_url"),
        "{}",
        r.body
    );
    assert!(api.fx.cloud.calls_of("create").is_empty());

    // Only the runner image, the thread image and the address: Kubernetes is available, and
    // OV4b's token route still answers `pairing_unavailable` (the installer inputs are missing).
    let api = api_with(|deps| {
        let mut s = deps.pairing.settings().clone();
        s.runner_binary_url = None;
        s.runner_binary_sha256 = None;
        s.runner_image = Some(format!(
            "registry.example/wrapt/wrapt@sha256:{}",
            "c".repeat(64)
        ));
        deps.pairing = Arc::new(PairingRuntime::new(s));
    })
    .await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    assert_eq!(
        choice(&r.body, "kubernetes")["available"],
        true,
        "{}",
        r.body
    );
    assert_eq!(choice(&r.body, "digitalocean")["available"], false);
    let r = api
        .call_as_session("sess-admin", "POST", TOKENS, TOKENS, &[], Some(json!({})))
        .await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable");
}

/// A Wrapt from a release has its program in the files of that release: only the thread image is
/// left to set. The AWS template knows one address with one checksum, so it still needs both.
#[tokio::test]
async fn a_release_needs_no_address_of_the_runner_program_except_for_aws() {
    let api = api_with(|deps| {
        let mut s = deps.pairing.settings().clone();
        s.runner_binary_url = None;
        s.runner_binary_sha256 = None;
        s.release = Some("0.1.0".to_owned());
        s.aws_template_url =
            Some("https://wrapt-runner.s3.eu-central-1.amazonaws.com/aws-runner.yaml".to_owned());
        deps.pairing = Arc::new(PairingRuntime::new(s));
    })
    .await;
    let r = get(&api, "sess-admin", OPTIONS, OPTIONS).await;
    for name in ["digitalocean", "other_provider"] {
        assert_eq!(choice(&r.body, name)["available"], true, "{}", r.body);
    }
    let aws = choice(&r.body, "aws");
    assert_eq!(aws["available"], false, "{aws}");
    assert!(
        aws["reason"]
            .as_str()
            .unwrap()
            .contains("runner_binary_url"),
        "{aws}"
    );
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
}

// --- creating --------------------------------------------------------------------------------

#[tokio::test]
async fn a_valid_create_records_the_server_calls_the_provider_and_hands_the_machine_a_token() {
    let api = Api::new().await;
    let fx = &api.fx;
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["provider"], "digitalocean");
    assert_eq!(r.body["name"], "cloud-1");
    assert_eq!(r.body["region"], "fra1");
    assert_eq!(r.body["size"], "s-2vcpu-4gb");
    assert_eq!(r.body["price_hourly"], 0.03571);
    assert_eq!(r.body["state"], "creating");
    assert_eq!(r.body["created_by"], "Fictional person");
    assert_eq!(r.body["connection"]["scope"], "org");
    let id = r.body["id"].as_str().unwrap().to_owned();
    assert!(
        !r.body.to_string().contains("wrpt_pair_"),
        "the token is only in the user data"
    );

    let (state, provider_ref) = state_of(fx, "cloud-1").await;
    assert_eq!(state, "creating");
    let droplets = fx.cloud.servers();
    assert_eq!(droplets.len(), 1);
    assert_eq!(
        provider_ref.as_deref(),
        Some(droplets[0].provider_ref.as_str())
    );
    assert_eq!(droplets[0].name, "cloud-1");
    assert_eq!(droplets[0].region, "fra1");
    assert!(
        droplets[0].tags.contains(&format!("wrapt-server-{id}")),
        "{:?}",
        droplets[0].tags
    );
    assert!(droplets[0].tags.contains(&"wrapt-runner".to_owned()));
    let calls = fx.cloud.calls_of("create");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].connection, Some(fx.cloud.org()));
    assert_eq!(
        calls[0].ctx,
        wrapt_integrations_api::CallCtx::Person(user(4))
    );

    // The user data is the cloud-init block with a token that claims once.
    let data = droplets[0].user_data.clone();
    assert!(data.starts_with("#cloud-config"), "{data}");
    assert!(data.contains("--pairing-token-file, /root/wrapt-pairing-token"));
    let token = token_in(&data);
    let key = MachineKey::generate().unwrap();
    let first = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.7").await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["state"], "pending");
    let (enabled, kind): (bool, String) =
        sqlx::query_as("SELECT enabled, kind FROM threads.runner_profile WHERE name = 'cloud-1'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(
        !enabled,
        "the profile waits for the fingerprint to be confirmed"
    );
    assert_eq!(kind, "docker");
    let other = MachineKey::generate().unwrap();
    let second = post_claim(fx, &claim_for(fx, &other, &token, &meta()), "198.51.100.8").await;
    assert_eq!(second.status, 401, "{}", second.body);
    assert_eq!(second.body["code"], "pairing_token_invalid");

    // The profile now shows the server it runs on, and the server shows its pairing.
    let uri = "/api/v1/admin/runners/cloud-1";
    let p = get(&api, "sess-admin", "/api/v1/admin/runners/{name}", uri).await;
    assert_eq!(p.body["server"]["id"], id, "{}", p.body);
    assert_eq!(p.body["server"]["provider"], "digitalocean");
    assert_eq!(p.body["server"]["state"], "creating");
    let one = format!("{SERVERS}/{id}");
    let s = get(&api, "sess-admin", ONE, &one).await;
    assert_eq!(s.status, 200, "{}", s.body);
    assert_eq!(s.body["pairing"]["state"], "pending");
    assert_eq!(s.body["pairing"]["fingerprint"], key.fingerprint());
    assert_eq!(s.body["profiles"], json!(["cloud-1"]));
}

#[tokio::test]
async fn creating_is_audited_and_announced_without_the_token() {
    let api = Api::new().await;
    let fx = &api.fx;
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let token = token_in(&fx.cloud.user_data());
    let audit = super::runner_pairing::audit_rows(fx, "threads.runner_server_created").await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert!(audit[0].1.contains("cloud-1") && audit[0].1.contains("digitalocean"));
    assert!(!audit[0].1.contains(token.as_str()), "{}", audit[0].1);
    let actions: Vec<String> = fx
        .events("threads.runner.changed")
        .await
        .iter()
        .map(|row| {
            sqlx::Row::get::<Value, _>(row, "payload")["action"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert!(
        actions.contains(&"server_created".to_owned()),
        "{actions:?}"
    );
}

#[tokio::test]
async fn a_taken_name_is_a_conflict_and_nothing_reaches_the_provider() {
    let api = Api::new().await;
    // `default` is the implicit profile every fixture announces.
    let r = create(&api, request(&api, "default")).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    assert!(api.fx.cloud.calls_of("create").is_empty());
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
}

#[tokio::test]
async fn an_unknown_region_or_size_or_a_bad_name_is_a_validation_error() {
    let api = Api::new().await;
    for (field, value) in [
        ("region", "mars1"),
        ("size", "s-1vcpu-1gb"),
        ("name", "Not A Name"),
    ] {
        let mut body = request(&api, "cloud-1");
        body[field] = json!(value);
        let r = create(&api, body).await;
        assert_eq!(r.status, 422, "{field}: {}", r.body);
    }
    // A size that exists, but not in that region.
    let mut body = request(&api, "cloud-1");
    body["size"] = json!("s-4vcpu-8gb");
    let r = create(&api, body).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(api.fx.cloud.calls_of("create").is_empty());
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
}

#[tokio::test]
async fn a_refusal_fails_the_server_spends_the_token_and_frees_the_name() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Refused {
        message: "You have reached your droplet limit".to_owned(),
    }));
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.reason(), "cloud_refused");
    assert!(r.body.to_string().contains("droplet limit"), "{}", r.body);
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed");
    assert!(token_spent(fx, "cloud-1").await);
    let failed = super::runner_pairing::audit_rows(fx, "threads.runner_server_create_failed").await;
    assert_eq!(failed.len(), 1, "{failed:?}");
    // The name is free again.
    fx.cloud.fail_create(None);
    let again = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(again.status, 201, "{}", again.body);
}

/// A create the provider fails with `error`: the answer, the failed row and its spent token.
async fn a_failed_create_maps_to(error: CloudError, status: u16, reason: &str) {
    let api = Api::new().await;
    let fx = &api.fx;
    let body = request(&api, "cloud-1");
    // The ownership check passes; the provider then fails the create itself.
    fx.cloud.fail_create(Some(error.clone()));
    let r = create(&api, body).await;
    assert_eq!(r.status, status, "{error:?}: {}", r.body);
    assert_eq!(r.reason(), reason, "{error:?}");
    assert_eq!(state_of(fx, "cloud-1").await.0, "failed", "{error:?}");
    assert!(token_spent(fx, "cloud-1").await, "{error:?}");
}

#[tokio::test]
async fn a_create_the_provider_says_is_not_ours_answers_403_and_fails_the_row() {
    a_failed_create_maps_to(CloudError::NotYours, 403, "cloud_connection_not_yours").await;
}

#[tokio::test]
async fn a_create_that_needs_a_new_sign_in_at_the_provider_answers_409_and_fails_the_row() {
    a_failed_create_maps_to(CloudError::NeedsReauth, 409, "cloud_reauth_needed").await;
}

#[tokio::test]
async fn a_create_for_a_connection_that_is_gone_answers_409_and_fails_the_row() {
    a_failed_create_maps_to(
        CloudError::ConnectionMissing,
        409,
        "cloud_connection_missing",
    )
    .await;
}

/// A create the provider does not answer: the row stays `requested` with a `202`.
async fn an_open_create_stays_requested(error: CloudError) {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(error.clone()));
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 202, "{error:?}: {}", r.body);
    assert_eq!(r.body["state"], "requested");
    let (state, provider_ref) = state_of(fx, "cloud-1").await;
    assert_eq!(
        (state.as_str(), provider_ref),
        ("requested", None),
        "{error:?}"
    );
    assert!(
        !token_spent(fx, "cloud-1").await,
        "the job may still find the droplet"
    );
}

#[tokio::test]
async fn an_unreachable_provider_leaves_the_server_requested_with_a_202() {
    an_open_create_stays_requested(CloudError::Unreachable).await;
}

#[tokio::test]
async fn a_limiting_provider_leaves_the_server_requested_with_a_202() {
    an_open_create_stays_requested(CloudError::RateLimited).await;
}

#[tokio::test]
async fn the_same_idempotency_key_creates_one_server() {
    let api = Api::with_idempotency().await;
    let fx = &api.fx;
    let first = create_as(
        &api,
        "sess-admin",
        request(&api, "cloud-1"),
        Some("server-1"),
    )
    .await;
    assert_eq!(first.status, 201, "{}", first.body);
    // The platform never replays a 2xx body that declared no resources: the retry is a `409`
    // that says the original completed, and nothing runs again.
    let again = create_as(
        &api,
        "sess-admin",
        request(&api, "cloud-1"),
        Some("server-1"),
    )
    .await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert_eq!(again.body["completed_status"], 201, "{}", again.body);
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.cloud_server").await,
        1
    );
    assert_eq!(fx.cloud.servers().len(), 1);
    assert_eq!(fx.cloud.calls_of("create").len(), 1);
}

#[tokio::test]
async fn two_requests_for_one_name_with_different_keys_create_one_server() {
    let api = Api::with_idempotency().await;
    let fx = &api.fx;
    let (a, b) = tokio::join!(
        create_as(&api, "sess-admin", request(&api, "cloud-1"), Some("key-a")),
        create_as(&api, "sess-admin", request(&api, "cloud-1"), Some("key-b")),
    );
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{} / {}", a.body, b.body);
    let loser = if a.status == 409 { &a } else { &b };
    assert_eq!(loser.code(), "conflict");
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.cloud_server").await,
        1
    );
    assert_eq!(fx.cloud.servers().len(), 1, "one droplet at the provider");
    assert_eq!(fx.cloud.calls_of("create").len(), 1);
}

#[tokio::test]
async fn a_name_a_live_server_reserves_cannot_be_used_by_any_other_path() {
    let api = Api::new().await;
    let fx = &api.fx;
    fx.cloud.fail_create(Some(CloudError::Unreachable));
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 202, "{}", r.body);
    // POST /admin/runners.
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            "/api/v1/admin/runners",
            "/api/v1/admin/runners",
            &[],
            Some(json!({"name": "cloud-1", "kind": "docker", "config": {"host": "tcp://10.0.0.9:2376"}})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.code(), "conflict");
    // A one-time token for that name (OV4b's route).
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            TOKENS,
            TOKENS,
            &[],
            Some(json!({"name": "cloud-1"})),
        )
        .await;
    assert_eq!(r.status, 409, "{}", r.body);
    // A machine that pairs with a token that is not the server's own and derives its name from
    // its host name: the reserved name is skipped.
    let other = api
        .call_as_session("sess-admin", "POST", TOKENS, TOKENS, &[], Some(json!({})))
        .await;
    assert_eq!(other.status, 201, "{}", other.body);
    let token = PairingToken::parse(other.body["token"].as_str().unwrap()).unwrap();
    let mut m = meta();
    m.hostname = "cloud-1".to_owned();
    let key = MachineKey::generate().unwrap();
    let r = post_claim(fx, &claim_for(fx, &key, &token, &m), "198.51.100.9").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM threads.runner_profile WHERE name LIKE 'cloud-%'")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(names, ["cloud-1-2"]);
    // The server row is still the only holder of the name.
    assert_eq!(state_of(fx, "cloud-1").await.0, "requested");
}

#[tokio::test]
async fn the_list_and_the_read_show_the_server_with_people_as_names() {
    let api = Api::new().await;
    let r = create(&api, request(&api, "cloud-1")).await;
    let id = r.body["id"].as_str().unwrap().to_owned();
    let list = get(&api, "sess-admin", SERVERS, SERVERS).await;
    assert_eq!(list.status, 200, "{}", list.body);
    let servers = list.body["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["id"], id);
    assert_eq!(servers[0]["created_by"], "Fictional person");
    let one = format!("{SERVERS}/{id}");
    let s = get(&api, "sess-admin", ONE, &one).await;
    assert_eq!(s.status, 200, "{}", s.body);
    assert_eq!(s.body["name"], "cloud-1");
    let missing = format!("{SERVERS}/{}", Uuid::now_v7());
    let s = get(&api, "sess-admin", ONE, &missing).await;
    assert_eq!(s.status, 404, "{}", s.body);
}

// --- T8: DigitalOcean from a laptop ------------------------------------------------------------

use super::runner_link_hub::{Started, World};
use wrapt_threads::runner::link_key::load_or_create;

/// A Wrapt on a laptop with the link running, whose droplets get `127.0.0.1` and whose servers
/// listen on `port` (default: a port nothing listens on).
pub(super) struct Laptop {
    pub(super) api: Api,
    pub(super) world: World,
    pub(super) port: u16,
    _hub: Started,
}

pub(super) async fn laptop_api_on(port: u16) -> Laptop {
    let mut fx = Fx::new().await;
    laptop(&mut fx.deps, true);
    let mut s = fx.deps.pairing.settings().clone();
    s.join_port = port;
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    fx.cloud.new_droplets_get("127.0.0.1");
    let world = World::new().await;
    let hub = world.hub(&fx, &[1]).await;
    Laptop {
        api: Api::over(fx).await,
        world,
        port,
        _hub: hub,
    }
}

pub(super) async fn laptop_api() -> Laptop {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    laptop_api_on(port).await
}

/// `(join_state, join_address, sealed, firewall_port, firewall_ref, public_ipv4)` of a server.
pub(super) type LaptopRow = (
    Option<String>,
    Option<String>,
    bool,
    Option<i32>,
    Option<String>,
    Option<String>,
);

pub(super) async fn laptop_row(fx: &Fx, name: &str) -> LaptopRow {
    sqlx::query_as(
        "SELECT t.join_state, t.join_address, t.join_sealed IS NOT NULL, s.firewall_port,
                s.firewall_ref, s.public_ipv4
         FROM threads.cloud_server s JOIN threads.runner_pairing_token t ON t.id = s.token_id
         WHERE s.name = $1",
    )
    .bind(name)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_laptop_server_gets_a_join_token_wait_mode_user_data_a_firewall_and_its_address() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    // The user data waits for Wrapt, with Wrapt's public key and the token.
    let user_data = fx.cloud.user_data();
    let key = load_or_create(&fx.deps).await.unwrap();
    assert!(user_data.contains("--wait-for-wrapt"), "{user_data}");
    assert!(user_data.contains(key.public_line()), "{user_data}");
    assert!(!user_data.contains("--server"), "{user_data}");
    let token = token_in(&user_data);
    // The token is a join token: sealed, with the address published after the firewall. The
    // running hub may already have tried the address (nothing listens there yet), so the state is
    // `waiting` or `unreachable`.
    let mut row = laptop_row(fx, "cloud-1").await;
    assert!(
        matches!(row.0.as_deref(), Some("waiting" | "unreachable")),
        "{:?}",
        row.0
    );
    row.0 = Some("waiting".to_owned());
    assert_eq!(
        row,
        (
            Some("waiting".to_owned()),
            Some(format!("127.0.0.1:{}", l.port)),
            true,
            Some(i32::from(l.port)),
            Some("fw-1".to_owned()),
            Some("127.0.0.1".to_owned()),
        )
    );
    let _ = token;
    // One firewall for the droplet, opening the join port only, with the person's connection.
    let calls = fx.cloud.firewall_calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].name, format!("wrapt-server-{id}"));
    assert_eq!(calls[0].provider_ref, fx.cloud.servers()[0].provider_ref);
    assert_eq!(calls[0].port, l.port);
    assert!(matches!(
        fx.cloud.calls_of("ensure_firewall")[0].ctx,
        CallCtx::Person(_)
    ));
    // The server shows its join and its port (the hub may already have tried the address).
    assert_eq!(r.body["firewall_port"], l.port);
    assert!(
        matches!(
            r.body["join"]["state"].as_str(),
            Some("waiting" | "unreachable")
        ),
        "{}",
        r.body
    );
    assert_eq!(r.body["join"]["address"], format!("127.0.0.1:{}", l.port));
    l.world.stop().await;
}

#[tokio::test]
async fn a_server_with_a_stable_address_never_gets_a_firewall_or_a_join() {
    let api = Api::new().await;
    let fx = &api.fx;
    let r = create(&api, request(&api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    reconcile_now(fx).await;
    assert!(fx.cloud.calls_of("ensure_firewall").is_empty());
    assert!(fx.cloud.calls_of("remove_firewall").is_empty());
    let (state, address, sealed, port, fw, _) = laptop_row(fx, "cloud-1").await;
    assert_eq!(
        (state, address, sealed, port, fw),
        (None, None, false, None, None)
    );
    assert!(r.body.get("join").is_none() && r.body.get("firewall_port").is_none());
    assert!(!fx.cloud.user_data().contains("--wait-for-wrapt"));
}

async fn reconcile_now(fx: &Fx) {
    wrapt_threads::runner::cloud::reconcile(&fx.deps)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_failed_firewall_leaves_the_server_without_an_address_and_the_next_run_settles_it() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    fx.cloud.fail_firewall(CloudError::Unreachable, 1);
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    // The droplet exists, but Wrapt must not dial a server without its firewall.
    let (_, address, _, port, fw, _) = laptop_row(fx, "cloud-1").await;
    assert_eq!((address, fw), (None, None));
    assert_eq!(port, Some(i32::from(l.port)));
    assert_eq!(r.body["join"]["state"], "waiting");
    assert!(r.body["join"].get("address").is_none(), "{}", r.body);
    reconcile_now(fx).await;
    let (state, address, _, _, fw, _) = laptop_row(fx, "cloud-1").await;
    // The hub may already have tried the new address (nothing listens there).
    assert!(
        matches!(state.as_deref(), Some("waiting" | "unreachable")),
        "{state:?}"
    );
    assert_eq!(address, Some(format!("127.0.0.1:{}", l.port)));
    assert_eq!(fw.as_deref(), Some("fw-1"));
    // The job used the connection of the row.
    let calls = fx.cloud.calls_of("ensure_firewall");
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        calls[1].ctx,
        CallCtx::System {
            connection: fx.cloud.org()
        }
    );
    l.world.stop().await;
}

#[tokio::test]
async fn a_refused_firewall_is_shown_on_the_server_which_keeps_its_state() {
    let l = laptop_api().await;
    let (api, fx) = (&l.api, &l.api.fx);
    fx.cloud.fail_firewall(
        CloudError::Refused {
            message: "The token cannot create firewalls.".to_owned(),
        },
        100,
    );
    let r = create(api, request(api, "cloud-1")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    reconcile_now(fx).await;
    let got = api
        .call_as_session(
            "sess-admin",
            "GET",
            ONE,
            &format!("{SERVERS}/{}", r.body["id"].as_str().unwrap()),
            &[],
            None,
        )
        .await;
    assert_eq!(got.body["state"], "running", "{}", got.body);
    assert!(
        got.body["error"]
            .as_str()
            .unwrap()
            .contains("The token cannot create firewalls."),
        "{}",
        got.body
    );
    assert!(got.body["join"].get("address").is_none(), "{}", got.body);
    l.world.stop().await;
}
