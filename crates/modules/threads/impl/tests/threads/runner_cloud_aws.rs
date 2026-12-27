//! OV4d D1: AWS through a CloudFormation quick-create link. Wrapt holds no
//! AWS keys: it serves the template, renders the link and tracks the row; the admin presses
//! Create in AWS. The machine is a claim of the token found in the link.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_runner_pairing::{MachineKey, PairingToken};
use wrapt_threads::runner::cloud::reconcile;
use wrapt_threads::runner::pairing::PairingRuntime;

use super::runner_cloud::{SERVERS, create_as, state_of, token_spent};
use super::runner_pairing::{claim_for, count, meta, post_claim};
use super::support::http::{Api, Reply};
use super::support::*;

const TEMPLATE_URL: &str = "https://wrapt-runner.s3.eu-central-1.amazonaws.com/aws-runner.yaml";
const MIN: i64 = 60;

async fn aws_api() -> Api {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    s.aws_template_url = Some(TEMPLATE_URL.to_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    Api::over(fx).await
}

async fn aws_api_with_idempotency() -> Api {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    s.aws_template_url = Some(TEMPLATE_URL.to_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    Api::over_with_idempotency(fx).await
}

fn aws_request(name: &str) -> Value {
    json!({"provider": "aws", "name": name, "region": "eu-central-1", "instance_type": "t3.large"})
}

async fn create_aws(api: &Api, body: Value) -> Reply {
    create_as(api, "sess-admin", body, None).await
}

async fn get_public(api: &Api, path: &str) -> Reply {
    let req = Request::builder()
        .method("GET")
        .uri(path)
        .body(Body::empty())
        .unwrap();
    api.run(path, req).await
}

/// Percent-decodes `value` (the link's own encoding; `+` is not a space here).
fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&value[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// The parts of a quick-create link.
struct Link {
    host: String,
    region: String,
    /// The raw (still encoded) `key=value` pairs after the fragment's `?`.
    raw: Vec<(String, String)>,
}

impl Link {
    fn parse(link: &str) -> Self {
        let rest = link.strip_prefix("https://").expect("an https link");
        let (host, rest) = rest.split_once('/').unwrap();
        assert_eq!(
            rest.split('?').next().unwrap(),
            "cloudformation/home",
            "{link}"
        );
        let (query, fragment) = rest.split_once('#').expect("a fragment");
        let region = query
            .strip_prefix("?")
            .or_else(|| query.split_once('?').map(|(_, q)| q))
            .unwrap()
            .strip_prefix("region=")
            .unwrap()
            .to_owned();
        let (path, params) = fragment.split_once('?').expect("fragment params");
        assert_eq!(path, "/stacks/create/review", "{link}");
        let raw = params
            .split('&')
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap();
                (k.to_owned(), v.to_owned())
            })
            .collect();
        Self {
            host: host.to_owned(),
            region,
            raw,
        }
    }

    fn raw(&self, key: &str) -> &str {
        &self
            .raw
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("no {key} in {:?}", self.raw))
            .1
    }

    fn get(&self, key: &str) -> String {
        decode(self.raw(key))
    }

    /// The `param_` values, decoded.
    fn params(&self) -> BTreeMap<String, String> {
        self.raw
            .iter()
            .filter_map(|(k, v)| k.strip_prefix("param_").map(|k| (k.to_owned(), decode(v))))
            .collect()
    }
}

// --- the link ------------------------------------------------------------------------------

#[tokio::test]
async fn the_link_has_the_region_host_the_s3_template_and_every_value_encoded() {
    let api = aws_api().await;
    let fx = &api.fx;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["provider"], "aws");
    assert_eq!(r.body["name"], "cloud-aws");
    assert_eq!(r.body["region"], "eu-central-1");
    assert_eq!(r.body["size"], "t3.large");
    assert_eq!(r.body["state"], "requested");
    let link = r.body["aws_link"].as_str().expect("an aws_link").to_owned();
    assert!(
        fx.cloud.calls().is_empty(),
        "AWS never calls a provider API"
    );

    let l = Link::parse(&link);
    assert_eq!(l.host, "eu-central-1.console.aws.amazon.com");
    assert_eq!(l.region, "eu-central-1");
    assert_eq!(l.get("templateURL"), TEMPLATE_URL);
    assert_eq!(l.get("stackName"), "wrapt-runner-cloud-aws");
    // Every value is URL-encoded: no raw `:`, `/` or `@` outside the console's own syntax.
    for (key, value) in &l.raw {
        assert!(
            value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_.~%".contains(c)),
            "{key} is not encoded: {value}"
        );
    }
    assert!(l.raw("templateURL").contains("%3A%2F%2F"));

    let p = l.params();
    assert_eq!(p["WraptUrl"], "https://wrapt.example");
    assert_eq!(p["CoreUrl"], "https://core.wrapt.example");
    assert_eq!(
        p["RunnerBinaryUrl"],
        "https://downloads.wrapt.example/wrapt-sandbox"
    );
    assert_eq!(p["RunnerBinarySha256"], "a".repeat(64));
    assert_eq!(
        p["ThreadImage"],
        format!("registry.example/wrapt/thread@sha256:{}", "b".repeat(64))
    );
    assert_eq!(p["InstanceType"], "t3.large");
    assert_eq!(p["RunnerName"], "cloud-aws");
    assert!(
        l.raw("param_ThreadImage").contains("%40sha256%3A"),
        "{}",
        l.raw("param_ThreadImage")
    );

    // The installer's checksum is the SHA-256 of the script Wrapt serves.
    let script = get_public(&api, "/runner/install.sh").await;
    let digest = hex(&Sha256::digest(script.body.as_str().unwrap().as_bytes()));
    assert_eq!(p["InstallerSha256"], digest);

    // The token in the link claims once and creates the disabled profile of the stack's name.
    let token = PairingToken::parse(&p["PairingToken"]).unwrap();
    let key = MachineKey::generate().unwrap();
    let first = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.7").await;
    assert_eq!(first.status, 200, "{}", first.body);
    let (enabled,): (bool,) =
        sqlx::query_as("SELECT enabled FROM threads.runner_profile WHERE name = 'cloud-aws'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(!enabled);
    let other = MachineKey::generate().unwrap();
    let second = post_claim(fx, &claim_for(fx, &other, &token, &meta()), "198.51.100.8").await;
    assert_eq!(second.status, 401, "{}", second.body);
    assert_eq!(second.body["code"], "pairing_token_invalid");
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[tokio::test]
async fn the_row_is_requested_with_the_stack_name_and_a_claim_makes_it_running() {
    let api = aws_api().await;
    let fx = &api.fx;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    let (state, provider_ref) = state_of(fx, "cloud-aws").await;
    assert_eq!(state, "requested");
    assert_eq!(provider_ref.as_deref(), Some("wrapt-runner-cloud-aws"));
    assert!(!token_spent(fx, "cloud-aws").await);
    let created = super::runner_pairing::audit_rows(fx, "threads.runner_server_created").await;
    assert_eq!(created.len(), 1, "{created:?}");
    assert!(!created[0].1.contains("wrpt_pair_"), "{}", created[0].1);

    let link = r.body["aws_link"].as_str().unwrap();
    let token = PairingToken::parse(&Link::parse(link).params()["PairingToken"]).unwrap();
    let key = MachineKey::generate().unwrap();
    let claimed = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.7").await;
    assert_eq!(claimed.status, 200, "{}", claimed.body);
    assert_eq!(state_of(fx, "cloud-aws").await.0, "running");

    // The server shows its pairing and the profile it serves; a later read has no link.
    let one = format!("{SERVERS}/{id}");
    let s = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &one,
            &[],
            None,
        )
        .await;
    assert_eq!(s.status, 200, "{}", s.body);
    assert_eq!(s.body["state"], "running");
    assert_eq!(s.body["pairing"]["state"], "pending");
    assert_eq!(s.body["profiles"], json!(["cloud-aws"]));
    assert!(s.body.get("aws_link").is_none(), "the link is shown once");
    assert!(!s.body.to_string().contains("wrpt_pair_"));
}

#[tokio::test]
async fn the_response_is_no_store_and_the_idempotency_layer_keeps_neither_link_nor_token() {
    let api = aws_api_with_idempotency().await;
    let fx = &api.fx;
    let first = create_as(&api, "sess-admin", aws_request("cloud-aws"), Some("aws-1")).await;
    assert_eq!(first.status, 201, "{}", first.body);
    assert_eq!(first.header("cache-control"), "no-store");
    let link = first.body["aws_link"].as_str().unwrap().to_owned();
    let token = Link::parse(&link).params()["PairingToken"].clone();
    let again = create_as(&api, "sess-admin", aws_request("cloud-aws"), Some("aws-1")).await;
    assert_eq!(
        again.status, 409,
        "an omitted body is never replayed: {}",
        again.body
    );
    assert!(!again.body.to_string().contains(&token));
    assert!(!again.body.to_string().contains("cloudformation"));
    let stored: Vec<String> = sqlx::query_scalar("SELECT i::text FROM api.idempotency i")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert!(!stored.is_empty(), "the outcome is recorded");
    assert!(
        stored
            .iter()
            .all(|row| !row.contains(&token) && !row.contains("cloudformation")),
        "{stored:?}"
    );
    assert_eq!(
        count(fx, "SELECT count(*) FROM threads.cloud_server").await,
        1
    );
}

// --- who may and what is refused -----------------------------------------------------------

#[tokio::test]
async fn only_an_admin_with_a_recent_sign_in_creates_and_nothing_is_set_up_without_the_template() {
    let api = aws_api().await;
    for (session, status) in [("sess-ann", 403), ("sess-admin-old", 403)] {
        let r = create_as(&api, session, aws_request("cloud-aws"), None).await;
        assert_eq!(r.status, status, "{session}: {}", r.body);
    }
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
    // Without the operator's template the choice is not set up.
    let plain = Api::new().await;
    let r = create_aws(&plain, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "cloud_unavailable");
}

#[tokio::test]
async fn a_bad_region_instance_type_or_name_is_refused_and_creates_nothing() {
    let api = aws_api().await;
    for (field, value) in [
        ("region", "eu-central-1.evil.example/x#"),
        ("region", "mars"),
        ("region", ""),
        ("instance_type", "p5.48xlarge"),
        ("instance_type", "t3.large&param_CoreUrl=x"),
        ("name", "Not A Name"),
    ] {
        let mut body = aws_request("cloud-aws");
        body[field] = json!(value);
        let r = create_aws(&api, body).await;
        assert_eq!(r.status, 422, "{field}={value}: {}", r.body);
    }
    let mut body = aws_request("cloud-aws");
    body.as_object_mut().unwrap().remove("instance_type");
    let r = create_aws(&api, body).await;
    assert_eq!(r.status, 422, "an instance type is required: {}", r.body);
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
async fn the_configured_instance_types_replace_the_templates_list() {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    s.aws_template_url = Some(TEMPLATE_URL.to_owned());
    s.aws_instance_types = vec!["m6i.xlarge".to_owned()];
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    let api = Api::over(fx).await;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(
        r.status, 422,
        "t3.large is not on the operator's list: {}",
        r.body
    );
    let mut body = aws_request("cloud-aws");
    body["instance_type"] = json!("m6i.xlarge");
    let r = create_aws(&api, body).await;
    assert_eq!(r.status, 201, "{}", r.body);
}

#[tokio::test]
async fn a_name_that_is_taken_or_reserved_is_a_conflict() {
    let api = aws_api().await;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        1
    );
}

// --- the job and destroying ----------------------------------------------------------------

#[tokio::test]
async fn an_unclaimed_token_that_expired_shows_not_paired() {
    let api = aws_api().await;
    let fx = &api.fx;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    fx.advance(61 * MIN);
    assert_eq!(reconcile(&fx.deps).await.unwrap(), 1);
    assert_eq!(state_of(fx, "cloud-aws").await.0, "failed");
    let one = format!("{SERVERS}/{id}");
    let s = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &one,
            &[],
            None,
        )
        .await;
    assert_eq!(s.body["state"], "failed", "{}", s.body);
    assert!(
        s.body["error"]
            .as_str()
            .unwrap()
            .contains("It has not paired. If you created the stack, delete it in AWS."),
        "{}",
        s.body
    );
    assert!(
        s.body["stack_url"]
            .as_str()
            .unwrap()
            .contains("wrapt-runner-cloud-aws")
    );
    assert!(fx.cloud.calls().is_empty());
}

#[tokio::test]
async fn destroying_an_aws_server_is_always_manual_and_yields_released_with_the_stack_url() {
    let api = aws_api().await;
    let fx = &api.fx;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id: Uuid = r.body["id"].as_str().unwrap().parse().unwrap();
    let token = PairingToken::parse(
        &Link::parse(r.body["aws_link"].as_str().unwrap()).params()["PairingToken"],
    )
    .unwrap();
    let key = MachineKey::generate().unwrap();
    let claimed = post_claim(fx, &claim_for(fx, &key, &token, &meta()), "198.51.100.7").await;
    assert_eq!(claimed.status, 200, "{}", claimed.body);

    let uri = format!("/api/v1/admin/runner-servers/{id}:destroy");
    let template = "/api/v1/admin/runner-servers/{id}:destroy";
    let provider = api
        .call_as_session(
            "sess-admin",
            "POST",
            template,
            &uri,
            &[],
            Some(json!({"mode": "provider"})),
        )
        .await;
    assert_eq!(provider.status, 422, "{}", provider.body);
    assert_eq!(state_of(fx, "cloud-aws").await.0, "running");

    let manual = api
        .call_as_session(
            "sess-admin",
            "POST",
            template,
            &uri,
            &[],
            Some(json!({"mode": "manual"})),
        )
        .await;
    assert_eq!(manual.status, 200, "{}", manual.body);
    assert_eq!(manual.body["state"], "released");
    let url = manual.body["stack_url"].as_str().unwrap();
    assert!(
        url.starts_with("https://eu-central-1.console.aws.amazon.com/cloudformation/home?region=eu-central-1#/stacks"),
        "{url}"
    );
    assert!(url.contains("wrapt-runner-cloud-aws"), "{url}");
    assert!(fx.cloud.calls().is_empty(), "no provider call for AWS");
    // The profile it served is retired.
    assert_eq!(
        count(
            fx,
            "SELECT count(*) FROM threads.runner_profile WHERE name = 'cloud-aws' AND retired_at IS NOT NULL"
        )
        .await,
        1
    );
}

// --- the template --------------------------------------------------------------------------

async fn template(api: &Api) -> serde_norway::Value {
    let r = get_public(api, "/runner/aws-runner.yaml").await;
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").contains("yaml"));
    assert!(!r.header("cache-control").contains("no-store"));
    serde_norway::from_str(r.body.as_str().unwrap()).expect("the template is YAML")
}

fn key<'a>(map: &'a serde_norway::Value, name: &str) -> &'a serde_norway::Value {
    map.get(name)
        .unwrap_or_else(|| panic!("no {name} in {map:?}"))
}

/// Every scalar and tag in a value, as text (a CloudFormation tag is kept with its value).
fn text_of(value: &serde_norway::Value, out: &mut String) {
    use serde_norway::Value::*;
    match value {
        String(s) => {
            out.push_str(s);
            out.push('\n');
        }
        Tagged(t) => {
            out.push_str(&format!("!{} ", t.tag));
            text_of(&t.value, out);
        }
        Sequence(items) => items.iter().for_each(|v| text_of(v, out)),
        Mapping(m) => m.iter().for_each(|(k, v)| {
            text_of(k, out);
            text_of(v, out);
        }),
        other => out.push_str(&format!("{other:?}\n")),
    }
}

#[tokio::test]
async fn the_template_parses_declares_every_parameter_the_link_sets_and_lists_the_instance_types() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let params = key(&doc, "Parameters").as_mapping().unwrap();
    let declared: BTreeSet<String> = params
        .keys()
        .map(|k| k.as_str().unwrap().to_owned())
        .collect();

    let r = create_aws(&api, aws_request("cloud-aws")).await;
    let set: BTreeSet<String> = Link::parse(r.body["aws_link"].as_str().unwrap())
        .params()
        .into_keys()
        .collect();
    assert!(set.is_subset(&declared), "{set:?} vs {declared:?}");
    for name in [
        "WraptUrl",
        "CoreUrl",
        "PairingToken",
        "InstallerSha256",
        "RunnerBinaryUrl",
        "RunnerBinarySha256",
        "ThreadImage",
        "InstanceType",
        "RunnerName",
    ] {
        assert!(set.contains(name), "the link does not set {name}");
    }
    // A parameter the link does not set has a default.
    for name in declared.difference(&set) {
        assert!(
            params.get(name.as_str()).unwrap().get("Default").is_some(),
            "{name} has no default"
        );
    }
    let instance = params.get("InstanceType").unwrap();
    let allowed: Vec<&str> = key(instance, "AllowedValues")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(allowed.contains(&"t3.large"));
    assert_eq!(key(instance, "Default"), "t3.large");
    // The instance types the API accepts are the template's.
    for t in &allowed {
        let mut body = aws_request(&format!("t-{}", t.replace('.', "-")));
        body["instance_type"] = json!(t);
        let r = create_aws(&api, body).await;
        assert_eq!(r.status, 201, "{t}: {}", r.body);
    }

    let outputs = key(&doc, "Outputs").as_mapping().unwrap();
    for name in ["InstanceId", "PublicIp"] {
        assert!(outputs.contains_key(name), "no output {name}");
    }
}

/// CloudFormation ignores quick-create URL parameters whose `NoEcho` is true ("Use
/// quick-create links"), so the required token would arrive blank. No parameter may set it.
#[tokio::test]
async fn no_template_parameter_is_no_echo_so_the_quick_create_link_fills_all_of_them() {
    let api = aws_api().await;
    let doc = template(&api).await;
    for (name, def) in key(&doc, "Parameters").as_mapping().unwrap() {
        assert!(
            def.get("NoEcho").is_none(),
            "{} sets NoEcho; a quick-create link would not fill it",
            name.as_str().unwrap()
        );
    }
}

#[tokio::test]
async fn the_template_has_no_inbound_rule_by_default_requires_imdsv2_and_tags_the_instance() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let resources = key(&doc, "Resources").as_mapping().unwrap();
    let of_type = |kind: &str| -> Vec<&serde_norway::Value> {
        resources
            .values()
            .filter(|r| r.get("Type").and_then(|t| t.as_str()) == Some(kind))
            .collect()
    };
    let groups = of_type("AWS::EC2::SecurityGroup");
    assert_eq!(groups.len(), 1);
    let props = key(groups[0], "Properties");
    assert!(
        props.get("SecurityGroupIngress").is_none(),
        "the runner dials Wrapt; nothing dials it"
    );
    // A separate ingress rule exists only under a condition (Wrapt dials the runner): the stable
    // path (`WraptDials` false) has no inbound rule at all.
    assert_eq!(
        applying_ingress(&doc, "false").len(),
        0,
        "no inbound rule by default"
    );

    let templates = of_type("AWS::EC2::LaunchTemplate");
    assert_eq!(templates.len(), 1);
    let data = key(key(templates[0], "Properties"), "LaunchTemplateData");
    let options = key(data, "MetadataOptions");
    assert_eq!(key(options, "HttpTokens"), "required");
    assert_eq!(key(options, "HttpEndpoint"), "enabled");

    let instances = of_type("AWS::EC2::Instance");
    assert_eq!(instances.len(), 1, "one EC2 instance");
    let props = key(instances[0], "Properties");
    let disk = &key(props, "BlockDeviceMappings").as_sequence().unwrap()[0];
    let ebs = key(disk, "Ebs");
    assert_eq!(key(ebs, "VolumeSize"), 60);
    assert_eq!(key(ebs, "VolumeType"), "gp3");
    let mut all = String::new();
    text_of(props, &mut all);
    assert!(
        all.contains(
            "/aws/service/canonical/ubuntu/server/24.04/stable/current/amd64/hvm/ebs-gp3/ami-id"
        ),
        "the Ubuntu 24.04 AMI comes from the public SSM parameter: {all}"
    );
    assert!(all.contains("LaunchTemplate") || props.get("LaunchTemplate").is_some());
    let tags: Vec<String> = key(props, "Tags")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|t| key(t, "Key").as_str().unwrap().to_owned())
        .collect();
    assert!(tags.contains(&"wrapt-runner".to_owned()), "{tags:?}");
    assert!(tags.contains(&"wrapt-server".to_owned()), "{tags:?}");
}

#[tokio::test]
async fn the_user_data_verifies_the_installer_before_running_it_and_never_echoes_the_token() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let resources = key(&doc, "Resources").as_mapping().unwrap();
    let mut script = String::new();
    for r in resources.values() {
        if let Some(found) = find_user_data(r) {
            script = found;
        }
    }
    assert!(!script.is_empty(), "no user data in the template");
    let lines: Vec<&str> = script.lines().collect();
    let at = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("no `{needle}` in:\n{script}"))
    };
    let download = at("/runner/install.sh");
    let verify = at("sha256sum -c");
    let run = at("wrapt-install.sh --runner");
    assert!(download < verify && verify < run, "{script}");
    assert!(
        lines[verify..run].iter().any(|l| l.contains("exit 1")),
        "a mismatch stops: {script}"
    );
    assert!(script.contains("${InstallerSha256}") && script.contains("${WraptUrl}"));
    assert!(script.contains("/root/wrapt-pairing-token"));
    assert!(script.contains("--pairing-token-file /root/wrapt-pairing-token"));
    assert!(script.contains("--server"), "{script}");
    // The token is written once, to a 0600 file, and appears nowhere else.
    assert_eq!(script.matches("${PairingToken}").count(), 1, "{script}");
    let token_line = at("${PairingToken}");
    assert!(
        lines[..token_line].iter().any(|l| l.contains("umask 077")
            || l.contains("chmod 0600")
            || l.contains("install -m 0600")),
        "the file is private before the token is written: {script}"
    );
    for forbidden in ["set -x", "echo", "logger", "tee ", "xtrace"] {
        assert!(
            !lines.iter().any(|l| l.contains(forbidden)),
            "`{forbidden}` could print the token: {script}"
        );
    }
}

/// The text of the first `Fn::Base64` or `!Base64` user data in a resource.
fn find_user_data(value: &serde_norway::Value) -> Option<String> {
    use serde_norway::Value::*;
    match value {
        Mapping(m) => {
            for (k, v) in m {
                if k.as_str() == Some("UserData") {
                    let mut out = std::string::String::new();
                    text_of(v, &mut out);
                    return Some(out);
                }
                if let Some(found) = find_user_data(v) {
                    return Some(found);
                }
            }
            None
        }
        Sequence(items) => items.iter().find_map(find_user_data),
        Tagged(t) => find_user_data(&t.value),
        _ => None,
    }
}

// --- T9: AWS from a laptop ---------------------------------------------------------------------

use super::runner_cloud::{laptop_api_on, laptop_row};
use wrapt_threads::runner::link_key::load_or_create;

/// The ingress resources that exist when the parameter `WraptDials` is `value`: the condition of
/// each is `!Equals [!Ref WraptDials, "true"]`, read from the template itself.
fn applying_ingress(doc: &serde_norway::Value, value: &str) -> Vec<serde_norway::Value> {
    let resources = key(doc, "Resources").as_mapping().unwrap();
    let conditions = doc.get("Conditions").and_then(|c| c.as_mapping());
    let holds = |name: &str| -> bool {
        let condition = conditions
            .and_then(|c| c.get(name))
            .unwrap_or_else(|| panic!("no condition {name}"));
        let serde_norway::Value::Tagged(tag) = condition else {
            panic!("{name} is not an !Equals: {condition:?}")
        };
        assert_eq!(tag.tag, "Equals", "{condition:?}");
        let args = tag.value.as_sequence().unwrap();
        let mut left = String::new();
        text_of(&args[0], &mut left);
        assert!(left.contains("WraptDials"), "{left}");
        args[1].as_str().unwrap() == value
    };
    resources
        .values()
        .filter(|r| {
            r.get("Type").and_then(|t| t.as_str()) == Some("AWS::EC2::SecurityGroupIngress")
        })
        .filter(|r| match r.get("Condition").and_then(|c| c.as_str()) {
            Some(name) => holds(name),
            None => true,
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn the_template_opens_the_pairing_port_only_when_wrapt_dials() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let params = key(&doc, "Parameters").as_mapping().unwrap();
    let dials = params.get("WraptDials").expect("WraptDials");
    assert_eq!(key(dials, "Default"), "false");
    let allowed: Vec<&str> = key(dials, "AllowedValues")
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(allowed, ["false", "true"]);
    assert!(applying_ingress(&doc, "false").is_empty());
    let on = applying_ingress(&doc, "true");
    assert_eq!(on.len(), 1, "{on:?}");
    let props = key(&on[0], "Properties");
    assert_eq!(key(props, "IpProtocol"), "tcp");
    assert_eq!(key(props, "FromPort"), 8097);
    assert_eq!(key(props, "ToPort"), 8097);
    assert_eq!(key(props, "CidrIp"), "0.0.0.0/0");
    let mut group = String::new();
    text_of(key(props, "GroupId"), &mut group);
    assert!(group.contains("RunnerSecurityGroup"), "{group}");
    // The group's description no longer claims there is never an inbound rule.
    let description = key(
        key(key(&doc, "Resources"), "RunnerSecurityGroup"),
        "Properties",
    )
    .get("GroupDescription")
    .unwrap()
    .as_str()
    .unwrap()
    .to_owned();
    assert!(!description.contains("No inbound rule;"), "{description}");
}

#[tokio::test]
async fn the_laptop_parameters_are_optional_and_checked() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let params = key(&doc, "Parameters").as_mapping().unwrap();
    for name in ["WraptUrl", "CoreUrl", "InstallerUrl", "WraptKey"] {
        let p = params.get(name).unwrap_or_else(|| panic!("no {name}"));
        assert_eq!(key(p, "Default"), "", "{name} is optional");
        let pattern = key(p, "AllowedPattern").as_str().unwrap();
        assert!(
            pattern.starts_with('(') && pattern.ends_with(")?"),
            "{name} allows empty: {pattern}"
        );
    }
    let key_pattern = key(params.get("WraptKey").unwrap(), "AllowedPattern")
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        key_pattern,
        "(ssh-ed25519 [A-Za-z0-9+/=]+( [A-Za-z0-9._@-]+)?)?"
    );
    // No parameter of the laptop path is NoEcho (a quick-create link would not fill it).
    for name in ["WraptDials", "InstallerUrl", "WraptKey"] {
        assert!(params.get(name).unwrap().get("NoEcho").is_none());
    }
}

#[tokio::test]
async fn the_user_data_picks_the_installer_and_the_mode_and_still_checks_the_checksum() {
    let api = aws_api().await;
    let doc = template(&api).await;
    let mut script = String::new();
    for r in key(&doc, "Resources").as_mapping().unwrap().values() {
        if let Some(found) = find_user_data(r) {
            script = found;
        }
    }
    assert!(script.contains("${InstallerUrl}"), "{script}");
    assert!(script.contains("${WraptUrl}/runner/install.sh"), "{script}");
    assert!(script.contains("${WraptDials}"), "{script}");
    assert!(
        script.contains("--wait-for-wrapt --wrapt-key '${WraptKey}'"),
        "{script}"
    );
    assert!(script.contains("--server '${CoreUrl}'"), "{script}");
    let lines: Vec<&str> = script.lines().collect();
    let pos = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    let url = pos("${InstallerUrl}");
    let verify = pos("sha256sum -c");
    let run = pos("wrapt-install.sh --runner");
    assert!(url < verify && verify < run, "{script}");
    assert!(
        lines[verify..run].iter().any(|l| l.contains("exit 1")),
        "{script}"
    );
}

fn laptop_aws_request(name: &str) -> Value {
    aws_request(name)
}

#[tokio::test]
async fn the_laptop_link_sets_the_wrapt_dials_parameters_with_a_join_token() {
    let l = laptop_api_on(8097).await;
    let (api, fx) = (&l.api, &l.api.fx);
    let r = create_aws(api, laptop_aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let link = Link::parse(r.body["aws_link"].as_str().unwrap());
    let params = link.params();
    let wrapt = load_or_create(&fx.deps).await.unwrap();
    assert_eq!(params["WraptDials"], "true");
    assert_eq!(
        params["InstallerUrl"],
        "https://wrapt-runner.s3.eu-central-1.amazonaws.com/install.sh"
    );
    assert_eq!(params["WraptKey"], wrapt.public_line());
    assert!(
        !params.contains_key("CoreUrl") && !params.contains_key("WraptUrl"),
        "{params:?}"
    );
    for name in [
        "PairingToken",
        "InstallerSha256",
        "RunnerBinaryUrl",
        "RunnerBinarySha256",
        "ThreadImage",
        "InstanceType",
        "RunnerName",
    ] {
        assert!(params.contains_key(name), "{name} missing");
    }
    // Every parameter is declared by the template.
    let doc = template(api).await;
    let declared: BTreeSet<String> = key(&doc, "Parameters")
        .as_mapping()
        .unwrap()
        .keys()
        .map(|k| k.as_str().unwrap().to_owned())
        .collect();
    assert!(params.keys().all(|k| declared.contains(k)), "{params:?}");
    // The token is a join token of the row: sealed, waiting, no address yet, no firewall.
    let (state, address, sealed, port, fw, _) = laptop_row(fx, "cloud-aws").await;
    assert_eq!(
        (state.as_deref(), address, sealed, port, fw),
        (Some("waiting"), None, true, None, None)
    );
    assert!(fx.cloud.calls_of("ensure_firewall").is_empty());
    l.world.stop().await;
}

#[tokio::test]
async fn the_stable_link_keeps_exactly_todays_parameters() {
    let api = aws_api().await;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    let params: BTreeSet<String> = Link::parse(r.body["aws_link"].as_str().unwrap())
        .params()
        .into_keys()
        .collect();
    let today: BTreeSet<String> = [
        "WraptUrl",
        "CoreUrl",
        "PairingToken",
        "InstallerSha256",
        "RunnerBinaryUrl",
        "RunnerBinarySha256",
        "ThreadImage",
        "InstanceType",
        "RunnerName",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    assert_eq!(params, today);
}

#[tokio::test]
async fn without_the_installer_copy_a_laptop_cannot_create_an_aws_server() {
    let mut fx = Fx::new().await;
    super::runner_cloud::laptop(&mut fx.deps, false);
    let world = super::runner_link_hub::World::new().await;
    let _hub = world.hub(&fx, &[1]).await;
    let api = Api::over(fx).await;
    let r = create_aws(&api, aws_request("cloud-aws")).await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert!(
        r.body.to_string().contains("aws_installer_url"),
        "{}",
        r.body
    );
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.cloud_server").await,
        0
    );
    world.stop().await;
}

#[tokio::test]
async fn a_pasted_address_lets_wrapt_dial_the_aws_server_and_pair_it() {
    use super::runner_join::{TokenMachine, await_joined};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let l = laptop_api_on(port).await;
    let (api, fx) = (&l.api, &l.api.fx);
    let r = create_aws(api, laptop_aws_request("cloud-aws")).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let id = r.body["id"].as_str().unwrap().to_owned();
    let params = Link::parse(r.body["aws_link"].as_str().unwrap()).params();
    let token = PairingToken::parse(&params["PairingToken"]).unwrap();
    let mut m = meta();
    m.link = Some(vec![1]);
    let machine = TokenMachine::on(
        fx,
        listener,
        &token,
        m,
        Arc::new(MachineKey::generate().unwrap()),
    )
    .await;
    // Nothing is dialed before the admin pastes the address.
    assert_eq!(machine.joins().len(), 0);
    let token_id: Uuid =
        sqlx::query_scalar("SELECT token_id FROM threads.cloud_server WHERE name = 'cloud-aws'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let uri = format!("/api/v1/admin/runner-pairing-tokens/{token_id}:address");
    let set = api
        .call_as_session(
            "sess-admin",
            "POST",
            "/api/v1/admin/runner-pairing-tokens/{id}:address",
            &uri,
            &[],
            Some(json!({"address": "127.0.0.1"})),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.body);
    assert_eq!(set.body["address"], format!("127.0.0.1:{port}"));
    await_joined(fx, token_id).await;
    let got = api
        .call_as_session(
            "sess-admin",
            "GET",
            "/api/v1/admin/runner-servers/{id}",
            &format!("{SERVERS}/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(got.body["state"], "running", "{}", got.body);
    assert_eq!(got.body["pairing"]["state"], "pending", "{}", got.body);
    assert_eq!(got.body["join"]["state"], "joined", "{}", got.body);
    assert_eq!(got.body["public_ipv4"], "127.0.0.1");
    drop(machine);
    l.world.stop().await;
}
