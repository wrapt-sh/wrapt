//! OV4d D3: the Kubernetes runner chart Wrapt serves as `/runner/chart.tgz`
//! and the Helm line from `POST /admin/runner-pairing-tokens:helm`. There is no Helm in CI: the
//! templates use a tiny subset of the template language (`.Values.x`, `.Release.Namespace`,
//! `quote`, `default` and `if`), and this file renders it. The check of the Role against the
//! calls the Kubernetes provider's client makes belongs to the runner agent's tests (D4).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value as Json, json};
use serde_norway::Value;
use wrapt_runner_pairing::{MachineKey, PairingToken};
use wrapt_threads::runner::chart_tgz::ROLE_RULES;
use wrapt_threads::runner::pairing::{PairingRuntime, PairingSettings};

use super::runner_pairing::{claim_for, count, meta, post_claim};
use super::support::http::{Api, Reply};
use super::support::*;

const HELM: &str = "/api/v1/admin/runner-pairing-tokens:helm";
const TOKENS: &str = "/api/v1/admin/runner-pairing-tokens";
const OPTIONS: &str = "/api/v1/admin/runner-servers/options";
const RUNNER_IMAGE: &str = "registry.example/wrapt/wrapt@sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const THREAD_IMAGE: &str = "registry.example/wrapt/thread@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

// --- the served chart ------------------------------------------------------------------------

async fn served_chart(api: &Api) -> (u16, Vec<(String, header::HeaderMap)>, Vec<u8>) {
    let req = Request::builder()
        .method("GET")
        .uri("/runner/chart.tgz")
        .body(Body::empty())
        .unwrap();
    let res = tower::ServiceExt::oneshot(api.app.clone(), req)
        .await
        .unwrap();
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    (status, vec![(String::new(), headers)], bytes.to_vec())
}

/// The files of a gzip ustar archive, in archive order: name, mode, mtime, uid, gid, content.
struct Entry {
    name: String,
    mode: u64,
    mtime: u64,
    uid: u64,
    gid: u64,
    body: String,
}

fn untar(gz: &[u8]) -> Vec<Entry> {
    let mut tar = Vec::new();
    flate2::read::GzDecoder::new(gz)
        .read_to_end(&mut tar)
        .expect("a gzip stream");
    let octal = |field: &[u8]| {
        let text: String = field
            .iter()
            .take_while(|b| **b != 0 && **b != b' ')
            .map(|b| *b as char)
            .collect();
        u64::from_str_radix(text.trim(), 8).unwrap_or(0)
    };
    let mut out = Vec::new();
    let mut at = 0;
    while at + 512 <= tar.len() {
        let header = &tar[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        assert_eq!(&header[257..262], b"ustar", "a ustar header");
        let name = String::from_utf8(
            header[..100]
                .iter()
                .copied()
                .take_while(|b| *b != 0)
                .collect(),
        )
        .unwrap();
        let prefix: Vec<u8> = header[345..500]
            .iter()
            .copied()
            .take_while(|b| *b != 0)
            .collect();
        assert!(prefix.is_empty(), "short names only");
        let size = usize::try_from(octal(&header[124..136])).unwrap();
        let kind = header[156];
        assert!(kind == b'0' || kind == 0, "regular files only");
        // The checksum is the sum of the header with the checksum field as spaces.
        let sum: u64 = header
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        assert_eq!(octal(&header[148..156]), sum, "checksum of {name}");
        let body = String::from_utf8(tar[at + 512..at + 512 + size].to_vec()).unwrap();
        out.push(Entry {
            name,
            mode: octal(&header[100..108]),
            mtime: octal(&header[136..148]),
            uid: octal(&header[108..116]),
            gid: octal(&header[116..124]),
            body,
        });
        at += 512 + size.div_ceil(512) * 512;
    }
    out
}

async fn chart_files(api: &Api) -> BTreeMap<String, String> {
    let (status, _, bytes) = served_chart(api).await;
    assert_eq!(status, 200);
    untar(&bytes)
        .into_iter()
        .map(|e| (e.name, e.body))
        .collect()
}

#[tokio::test]
async fn the_chart_is_a_public_deterministic_gzip_tar_of_the_embedded_files() {
    let api = Api::new().await;
    let (status, headers, first) = served_chart(&api).await;
    assert_eq!(status, 200);
    let headers = &headers[0].1;
    assert_eq!(headers[header::CONTENT_TYPE], "application/gzip");
    assert!(
        !headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("no-store")
    );
    assert_eq!(&first[..2], &[0x1f, 0x8b], "gzip");
    let (_, _, second) = served_chart(&api).await;
    assert_eq!(first, second, "identical bytes on every call");
    // Another instance serves the same bytes.
    let other = Api::new().await;
    assert_eq!(served_chart(&other).await.2, first);

    let entries = untar(&first);
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    for want in [
        "wrapt-runner/Chart.yaml",
        "wrapt-runner/values.yaml",
        "wrapt-runner/templates/deployment.yaml",
        "wrapt-runner/templates/rbac.yaml",
        "wrapt-runner/templates/networkpolicy.yaml",
        "wrapt-runner/templates/secret.yaml",
        "wrapt-runner/templates/service.yaml",
        "wrapt-runner/templates/link-service.yaml",
        "wrapt-runner/templates/serviceaccount.yaml",
        "wrapt-runner/templates/pvc.yaml",
    ] {
        assert!(names.contains(&want), "{want} in {names:?}");
    }
    assert!(names.iter().all(|n| n.starts_with("wrapt-runner/")));
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted, "a fixed order");
    for e in &entries {
        assert_eq!(
            (e.mtime, e.uid, e.gid, e.mode),
            (0, 0, 0, 0o644),
            "{}",
            e.name
        );
    }
    // The version and the app version are Wrapt's.
    let chart: Value = serde_norway::from_str(
        &entries
            .iter()
            .find(|e| e.name == "wrapt-runner/Chart.yaml")
            .unwrap()
            .body,
    )
    .unwrap();
    assert_eq!(chart["name"], "wrapt-runner");
    assert_eq!(chart["apiVersion"], "v2");
    assert_eq!(chart["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(chart["appVersion"], env!("CARGO_PKG_VERSION"));
    // Nothing in it is a secret.
    let all: String = entries.iter().map(|e| e.body.as_str()).collect();
    assert!(!all.contains("wrpt_pair_"));
}

// --- the minimal template renderer -----------------------------------------------------------

fn lookup<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(root, |v, part| v.get(part))
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => panic!("not a scalar: {other:?}"),
    }
}

struct Rendered {
    text: String,
    /// Every `.Values.x` the template referred to.
    refs: BTreeSet<String>,
}

/// Renders `template` with `values` and the release namespace. Anything beyond the allowed subset
/// panics: the templates stay renderable without Helm.
fn render(template: &str, values: &Value, namespace: &str) -> Rendered {
    let mut out = String::new();
    let mut refs = BTreeSet::new();
    let mut stack: Vec<bool> = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let (before, after) = rest.split_at(start);
        let active = stack.iter().all(|b| *b);
        let end = after.find("}}").expect("an unclosed action");
        let mut action = &after[2..end];
        let mut before = before;
        if let Some(trimmed) = action.strip_prefix('-') {
            before = before.trim_end();
            action = trimmed;
        }
        let mut trim_after = false;
        if let Some(trimmed) = action.strip_suffix('-') {
            trim_after = true;
            action = trimmed;
        }
        if active {
            out.push_str(before);
        }
        rest = &after[end + 2..];
        if trim_after {
            rest = rest.trim_start();
        }
        let action = action.trim();
        if let Some(cond) = action.strip_prefix("if ") {
            let path = cond.trim().strip_prefix(".Values.").expect("if on a value");
            refs.insert(path.to_owned());
            stack.push(truthy(lookup(values, path)));
        } else if action == "end" {
            stack.pop().expect("an end without an if");
        } else if active {
            let mut parts = action.split('|').map(str::trim);
            let term = |t: &str, refs: &mut BTreeSet<String>| -> Option<Value> {
                if let Some(path) = t.strip_prefix(".Values.") {
                    refs.insert(path.to_owned());
                    return lookup(values, path).cloned();
                }
                if t == ".Release.Namespace" {
                    return Some(Value::String(namespace.to_owned()));
                }
                if let Some(s) = t.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
                    return Some(Value::String(s.to_owned()));
                }
                if let Ok(n) = t.parse::<u64>() {
                    return Some(Value::Number(n.into()));
                }
                panic!("unsupported term `{t}`");
            };
            let mut value = term(parts.next().unwrap(), &mut refs);
            for pipe in parts {
                if pipe == "quote" {
                    let s = value.as_ref().map(scalar).unwrap_or_default();
                    value = Some(Value::String(format!(
                        "\"{}\"",
                        s.replace('\\', "\\\\").replace('"', "\\\"")
                    )));
                } else if let Some(fallback) = pipe.strip_prefix("default ") {
                    if !truthy(value.as_ref()) {
                        value = term(fallback.trim(), &mut refs);
                    }
                } else {
                    panic!("unsupported function `{pipe}`");
                }
            }
            out.push_str(&value.as_ref().map(scalar).unwrap_or_default());
        }
    }
    assert!(stack.is_empty(), "an if without an end");
    if stack.iter().all(|b| *b) {
        out.push_str(rest);
    }
    Rendered { text: out, refs }
}

fn merge(values: &mut Value, over: &[(&str, Value)]) {
    for (k, v) in over {
        values
            .as_mapping_mut()
            .unwrap()
            .insert(Value::String((*k).to_owned()), v.clone());
    }
}

/// Every Kubernetes object of the chart's templates, rendered.
struct Chart {
    objects: Vec<Value>,
    refs: BTreeSet<String>,
    values: Value,
    rendered: String,
}

async fn chart_with(api: &Api, namespace: &str, over: &[(&str, Value)]) -> Chart {
    let files = chart_files(api).await;
    let mut values: Value = serde_norway::from_str(&files["wrapt-runner/values.yaml"]).unwrap();
    merge(&mut values, over);
    let mut objects = Vec::new();
    let mut refs = BTreeSet::new();
    let mut rendered = String::new();
    for (name, body) in &files {
        if !name.starts_with("wrapt-runner/templates/") {
            continue;
        }
        let r = render(body, &values, namespace);
        refs.extend(r.refs.clone());
        rendered.push_str(&r.text);
        rendered.push('\n');
        for doc in serde_norway::Deserializer::from_str(&r.text) {
            let object: Value = serde::Deserialize::deserialize(doc)
                .unwrap_or_else(|e| panic!("{name} does not render to YAML: {e}\n{}", r.text));
            if !object.is_null() {
                objects.push(object);
            }
        }
    }
    Chart {
        objects,
        refs,
        values,
        rendered,
    }
}

impl Chart {
    fn of(&self, kind: &str) -> Vec<&Value> {
        self.objects.iter().filter(|o| o["kind"] == kind).collect()
    }

    fn one(&self, kind: &str, name: &str) -> &Value {
        let found: Vec<_> = self
            .of(kind)
            .into_iter()
            .filter(|o| o["metadata"]["name"] == name)
            .collect();
        assert_eq!(found.len(), 1, "{kind} {name} in the chart");
        found[0]
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_sequence()
        .map(|s| s.iter().map(scalar).collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn every_value_a_template_uses_exists_in_values_yaml_and_the_defaults_render_to_kubernetes_yaml()
 {
    let api = Api::new().await;
    let chart = chart_with(&api, "wrapt-runner-ci", &[]).await;
    assert!(!chart.refs.is_empty());
    for path in &chart.refs {
        assert!(
            lookup(&chart.values, path).is_some(),
            ".Values.{path} is not in values.yaml"
        );
    }
    for object in &chart.objects {
        assert!(object["apiVersion"].is_string(), "{object:?}");
        assert!(object["kind"].is_string(), "{object:?}");
        assert!(object["metadata"]["name"].is_string(), "{object:?}");
    }
    let kinds: BTreeSet<String> = chart.objects.iter().map(|o| scalar(&o["kind"])).collect();
    for kind in [
        "Deployment",
        "PersistentVolumeClaim",
        "Secret",
        "ServiceAccount",
        "Role",
        "RoleBinding",
        "ClusterRole",
        "Service",
        "NetworkPolicy",
    ] {
        assert!(kinds.contains(kind), "no {kind} in {kinds:?}");
    }
    // The optional values leave their lines out when unset and put them in when set.
    assert!(!chart.rendered.contains("runtimeClassName"));
    assert!(!chart.rendered.contains("storageClassName"));
    assert!(!chart.rendered.contains("snapshotClassName"));
    assert!(!chart.rendered.contains("WRAPT_RUNNER_NODE_SELECTOR"));
    assert!(!chart.rendered.contains("WRAPT_RUNNER_TOLERATIONS"));
    let set = chart_with(
        &api,
        "wrapt-runner-ci",
        &[
            ("runtimeClassName", Value::String("sysbox-runc".into())),
            ("storageClassName", Value::String("fast".into())),
            ("snapshotClassName", Value::String("snaps".into())),
            ("nodeSelector", Value::String("pool=threads".into())),
            (
                "tolerations",
                Value::String("dedicated=threads:NoSchedule".into()),
            ),
        ],
    )
    .await;
    for want in [
        "sysbox-runc",
        "fast",
        "snaps",
        "WRAPT_RUNNER_NODE_SELECTOR",
        "pool=threads",
        "WRAPT_RUNNER_TOLERATIONS",
        "dedicated=threads:NoSchedule",
    ] {
        assert!(set.rendered.contains(want), "{want} is rendered when set");
    }
}

#[tokio::test]
async fn the_templates_use_only_the_small_template_subset() {
    let api = Api::new().await;
    for (name, body) in chart_files(&api).await {
        if !name.starts_with("wrapt-runner/templates/") {
            continue;
        }
        let mut rest = body.as_str();
        let mut ifs = 0;
        while let Some(start) = rest.find("{{") {
            let end = rest[start..].find("}}").unwrap() + start;
            let action = rest[start + 2..end].trim_matches(|c: char| c == '-' || c.is_whitespace());
            let allowed = action.starts_with(".Values.")
                || action.starts_with(".Release.Namespace")
                || action.starts_with("if .Values.")
                || action == "end";
            assert!(allowed, "{name}: `{action}`");
            for pipe in action.split('|').skip(1).map(str::trim) {
                assert!(
                    pipe == "quote" || pipe.starts_with("default "),
                    "{name}: `{pipe}`"
                );
            }
            if action.starts_with("if ") {
                ifs += 1;
            }
            rest = &rest[end + 2..];
        }
        let _ = ifs;
    }
}

#[tokio::test]
async fn the_role_is_namespaced_has_no_wildcard_and_matches_the_rules_file() {
    let api = Api::new().await;
    let chart = chart_with(&api, "wrapt-runner-ci", &[]).await;
    assert!(
        chart.of("ClusterRoleBinding").is_empty(),
        "no cluster-wide binding"
    );
    // Everything namespaced lives in the release namespace.
    for object in &chart.objects {
        let kind = scalar(&object["kind"]);
        if matches!(kind.as_str(), "ClusterRole") {
            continue;
        }
        assert_eq!(
            object["metadata"]["namespace"], "wrapt-runner-ci",
            "{kind} {:?}",
            object["metadata"]["name"]
        );
    }
    let roles = chart.of("Role");
    assert_eq!(roles.len(), 1);
    let mut rules: BTreeSet<(String, String, Vec<String>)> = BTreeSet::new();
    for rule in roles[0]["rules"].as_sequence().unwrap() {
        let groups = strings(&rule["apiGroups"]);
        let resources = strings(&rule["resources"]);
        let mut verbs = strings(&rule["verbs"]);
        verbs.sort();
        for text in groups.iter().chain(&resources).chain(&verbs) {
            assert!(!text.contains('*'), "no wildcard: {rule:?}");
        }
        assert!(rule.get("nonResourceURLs").is_none());
        for g in &groups {
            for r in &resources {
                rules.insert((g.clone(), r.clone(), verbs.clone()));
            }
        }
    }
    // The machine-readable list is the Role.
    let mut listed: BTreeSet<(String, String, Vec<String>)> = BTreeSet::new();
    for line in ROLE_RULES
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let cols: Vec<&str> = line.split('\t').collect();
        assert_eq!(cols.len(), 3, "{line:?}");
        let mut verbs: Vec<String> = cols[2].split(',').map(str::to_owned).collect();
        verbs.sort();
        listed.insert((cols[0].to_owned(), cols[1].to_owned(), verbs));
    }
    assert_eq!(rules, listed);
    // Pods, exec, logs, claims, config maps and snapshots, and nothing else.
    let resources: BTreeSet<&str> = rules.iter().map(|(_, r, _)| r.as_str()).collect();
    assert_eq!(
        resources,
        BTreeSet::from([
            "configmaps",
            "persistentvolumeclaims",
            "pods",
            "pods/exec",
            "pods/log",
            "volumesnapshots",
        ])
    );
    assert!(
        rules
            .iter()
            .any(|(g, r, _)| g == "snapshot.storage.k8s.io" && r == "volumesnapshots")
    );

    // The namespace read: a ClusterRole for that one name, bound only by a RoleBinding.
    let cluster_roles = chart.of("ClusterRole");
    assert_eq!(cluster_roles.len(), 1);
    let rule = &cluster_roles[0]["rules"].as_sequence().unwrap()[0];
    assert_eq!(strings(&rule["resources"]), ["namespaces"]);
    assert_eq!(strings(&rule["verbs"]), ["get"]);
    assert_eq!(strings(&rule["resourceNames"]), ["wrapt-runner-ci"]);
    assert_eq!(cluster_roles[0]["rules"].as_sequence().unwrap().len(), 1);
    let bound: Vec<_> = chart
        .of("RoleBinding")
        .into_iter()
        .filter(|b| b["roleRef"]["kind"] == "ClusterRole")
        .collect();
    assert_eq!(bound.len(), 1, "one RoleBinding to the ClusterRole");
    assert_eq!(
        bound[0]["roleRef"]["name"],
        cluster_roles[0]["metadata"]["name"]
    );
    // Both bindings name the controller's ServiceAccount in the release namespace.
    for binding in chart.of("RoleBinding") {
        let subject = &binding["subjects"].as_sequence().unwrap()[0];
        assert_eq!(subject["kind"], "ServiceAccount");
        assert_eq!(subject["name"], "wrapt-runner");
        assert_eq!(subject["namespace"], "wrapt-runner-ci");
    }
}

#[tokio::test]
async fn the_thread_service_account_exists_without_a_mounted_token() {
    let api = Api::new().await;
    let chart = chart_with(&api, "wrapt-runner-ci", &[]).await;
    // The name the Kubernetes provider gives thread pods by default.
    let thread = chart.one("ServiceAccount", "harness-thread");
    assert_eq!(thread["automountServiceAccountToken"], false);
    let controller = chart.one("ServiceAccount", "wrapt-runner");
    assert_ne!(controller["automountServiceAccountToken"], false);
    // No Role is bound to the thread pods' ServiceAccount.
    for binding in chart.of("RoleBinding") {
        assert!(
            binding["subjects"]
                .as_sequence()
                .unwrap()
                .iter()
                .all(|s| s["name"] != "harness-thread")
        );
    }
}

#[tokio::test]
async fn two_network_policies_select_the_runner_and_the_threads_separately() {
    let api = Api::new().await;
    let chart = chart_with(&api, "wrapt-runner-ci", &[]).await;
    let policies = chart.of("NetworkPolicy");
    assert_eq!(policies.len(), 2);
    let selector = |p: &Value| -> BTreeMap<String, String> {
        p["spec"]["podSelector"]["matchLabels"]
            .as_mapping()
            .map(|m| m.iter().map(|(k, v)| (scalar(k), scalar(v))).collect())
            .unwrap_or_default()
    };
    for p in &policies {
        assert!(
            !selector(p).is_empty(),
            "a policy that selects all pods: {p:?}"
        );
        assert!(p["spec"]["podSelector"].get("matchExpressions").is_none());
    }
    let guests: Vec<_> = policies
        .iter()
        .filter(|p| selector(p).get("harness.kind").map(String::as_str) == Some("machine"))
        .collect();
    let controllers: Vec<_> = policies
        .iter()
        .filter(|p| {
            selector(p)
                .get("app.kubernetes.io/name")
                .map(String::as_str)
                == Some("wrapt-runner")
        })
        .collect();
    assert_eq!((guests.len(), controllers.len()), (1, 1));
    let (guest, controller) = (guests[0], controllers[0]);
    assert_ne!(selector(guest), selector(controller));
    // The runner pod does not carry the thread label, so the selectors never overlap.
    let runner_labels =
        chart.one("Deployment", "wrapt-runner")["spec"]["template"]["metadata"]["labels"].clone();
    assert!(runner_labels.get("harness.kind").is_none());

    let ports = |rule: &Value| -> Vec<u64> {
        rule["ports"]
            .as_sequence()
            .map(|ps| ps.iter().map(|p| p["port"].as_u64().unwrap()).collect())
            .unwrap_or_default()
    };
    let has_dns = |rules: &Value| {
        rules
            .as_sequence()
            .unwrap()
            .iter()
            .any(|r| ports(r).contains(&53))
    };

    // Guests: no ingress; egress to the forward pods' two ports, DNS and the public internet.
    assert_eq!(strings(&guest["spec"]["policyTypes"]).len(), 2);
    assert!(
        guest["spec"].get("ingress").is_none()
            || guest["spec"]["ingress"].as_sequence().unwrap().is_empty(),
        "threads accept nothing"
    );
    let egress = guest["spec"]["egress"].as_sequence().unwrap();
    assert!(has_dns(&guest["spec"]["egress"]));
    let to_runner: Vec<_> = egress
        .iter()
        .filter(|r| {
            r["to"]
                .as_sequence()
                .is_some_and(|to| to.iter().any(|t| t.get("podSelector").is_some()))
        })
        .collect();
    assert_eq!(to_runner.len(), 1, "one rule reaches pods: the forward");
    let mut forward_ports = ports(to_runner[0]);
    forward_ports.sort_unstable();
    assert_eq!(forward_ports, [8081, 8091]);
    assert_eq!(
        to_runner[0]["to"][0]["podSelector"]["matchLabels"]["app.kubernetes.io/name"],
        "wrapt-runner"
    );
    let internet: Vec<_> = egress
        .iter()
        .filter(|r| {
            r["to"]
                .as_sequence()
                .is_some_and(|to| to.iter().any(|t| t.get("ipBlock").is_some()))
        })
        .collect();
    assert_eq!(internet.len(), 1);
    let block = &internet[0]["to"][0]["ipBlock"];
    assert_eq!(block["cidr"], "0.0.0.0/0");
    let except = strings(&block["except"]);
    for range in [
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "169.254.0.0/16",
    ] {
        assert!(except.contains(&range.to_owned()), "{range} in {except:?}");
    }

    // The runner pod: ingress on 8081 and 8091 only, from thread pods; egress to the API,
    // Wrapt's ports and DNS.
    let ingress = controller["spec"]["ingress"].as_sequence().unwrap();
    assert_eq!(ingress.len(), 1);
    let mut in_ports = ports(&ingress[0]);
    in_ports.sort_unstable();
    assert_eq!(in_ports, [8081, 8091]);
    assert_eq!(ingress[0]["from"].as_sequence().unwrap().len(), 1);
    assert_eq!(
        ingress[0]["from"][0]["podSelector"]["matchLabels"]["harness.kind"],
        "machine"
    );
    assert!(has_dns(&controller["spec"]["egress"]));
    let out: BTreeSet<u64> = controller["spec"]["egress"]
        .as_sequence()
        .unwrap()
        .iter()
        .flat_map(ports)
        .collect();
    for want in [443, 8091, 53] {
        assert!(out.contains(&want), "egress port {want} in {out:?}");
    }
    assert!(
        !out.contains(&8081),
        "the controller never dials its own forward"
    );
}

#[tokio::test]
async fn the_deployment_runs_the_k8s_runner_with_the_token_from_the_secret() {
    let api = Api::new().await;
    let chart = chart_with(
        &api,
        "wrapt-runner-ci",
        &[
            ("server", Value::String("https://core.wrapt.example".into())),
            ("image", Value::String(RUNNER_IMAGE.into())),
            ("threadImage", Value::String(THREAD_IMAGE.into())),
            ("pairingToken", Value::String("wrpt_pair_FICTIONAL".into())),
        ],
    )
    .await;
    let deployment = chart.one("Deployment", "wrapt-runner");
    assert_eq!(deployment["spec"]["replicas"], 1);
    assert_eq!(deployment["spec"]["strategy"]["type"], "Recreate");
    let pod = &deployment["spec"]["template"]["spec"];
    assert_eq!(pod["serviceAccountName"], "wrapt-runner");
    let container = &pod["containers"][0];
    assert_eq!(container["image"], RUNNER_IMAGE);
    let argv: Vec<String> = strings(&container["command"])
        .into_iter()
        .chain(strings(&container["args"]))
        .collect();
    assert_eq!(
        argv.join(" "),
        "wrapt-sandbox runner run --kind k8s --state-dir /var/lib/wrapt-runner --server \
         https://core.wrapt.example --pairing-token-file /etc/wrapt-pairing/token"
    );
    assert!(
        !argv.iter().any(|a| a.contains("wrpt_pair_")),
        "the token is never in argv"
    );
    // The thread image and the namespace reach the agent through the environment.
    let env: BTreeMap<String, Value> = container["env"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|e| (scalar(&e["name"]), e.clone()))
        .collect();
    assert_eq!(env["WRAPT_RUNNER_THREAD_IMAGE"]["value"], THREAD_IMAGE);
    assert_eq!(
        env["POD_NAMESPACE"]["valueFrom"]["fieldRef"]["fieldPath"],
        "metadata.namespace"
    );
    // The token comes from the Secret, mounted read-only; the state is on the claim.
    let volumes = pod["volumes"].as_sequence().unwrap();
    let secret_volume = volumes
        .iter()
        .find(|v| v.get("secret").is_some())
        .expect("a secret volume");
    assert_eq!(
        secret_volume["secret"]["secretName"],
        "wrapt-runner-pairing"
    );
    let mount = |path: &str| {
        container["volumeMounts"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|m| m["mountPath"] == path)
            .unwrap_or_else(|| panic!("no mount at {path}"))
            .clone()
    };
    assert_eq!(mount("/etc/wrapt-pairing")["readOnly"], true);
    assert_eq!(mount("/etc/wrapt-pairing")["name"], secret_volume["name"]);
    let state = mount("/var/lib/wrapt-runner");
    let claim_volume = volumes
        .iter()
        .find(|v| v.get("persistentVolumeClaim").is_some())
        .unwrap();
    assert_eq!(state["name"], claim_volume["name"]);
    let claim = chart.one(
        "PersistentVolumeClaim",
        &scalar(&claim_volume["persistentVolumeClaim"]["claimName"]),
    );
    assert_eq!(claim["spec"]["resources"]["requests"]["storage"], "1Gi");
    let secret = chart.one("Secret", "wrapt-runner-pairing");
    assert_eq!(secret["stringData"]["token"], "wrpt_pair_FICTIONAL");
    // The token appears in the Secret and nowhere else.
    assert_eq!(chart.rendered.matches("wrpt_pair_FICTIONAL").count(), 1);
    // The forward service the thread pods reach.
    let service = chart.one("Service", "wrapt-runner-forward");
    let mut service_ports: Vec<u64> = service["spec"]["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|p| p["port"].as_u64().unwrap())
        .collect();
    service_ports.sort_unstable();
    assert_eq!(service_ports, [8081, 8091]);
    assert_eq!(
        service["spec"]["selector"]["app.kubernetes.io/name"],
        "wrapt-runner"
    );
}

/// A fresh state volume is root-owned, and the runner image runs as uid 10001, so the
/// pod's `fsGroup` makes the machine key's directory writable for it.
#[tokio::test]
async fn the_pod_makes_the_state_volume_writable_for_the_runner_user() {
    let api = Api::new().await;
    let chart = chart_with(
        &api,
        "wrapt-runner-ci",
        &[
            ("server", Value::String("https://core.wrapt.example".into())),
            ("image", Value::String(RUNNER_IMAGE.into())),
            ("threadImage", Value::String(THREAD_IMAGE.into())),
            ("pairingToken", Value::String("wrpt_pair_FICTIONAL".into())),
        ],
    )
    .await;
    let deployment = chart.one("Deployment", "wrapt-runner");
    let context = &deployment["spec"]["template"]["spec"]["securityContext"];
    assert_eq!(context["fsGroup"], 10001);
    assert_eq!(context["fsGroupChangePolicy"], "OnRootMismatch");
}

// --- OV4d2 T10: the link service (Wrapt dials the cluster agent) -------------------------------

const WRAPT_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleExampleExampleExampleExample";

fn laptop_values(link_service: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("image", Value::String(RUNNER_IMAGE.into())),
        ("threadImage", Value::String(THREAD_IMAGE.into())),
        ("pairingToken", Value::String("wrpt_pair_FICTIONAL".into())),
        ("linkService", Value::String(link_service.into())),
        ("wraptKey", Value::String(WRAPT_KEY.into())),
    ]
}

fn argv_of(chart: &Chart) -> Vec<String> {
    let deployment = chart.one("Deployment", "wrapt-runner");
    let container = &deployment["spec"]["template"]["spec"]["containers"][0];
    strings(&container["command"])
        .into_iter()
        .chain(strings(&container["args"]))
        .collect()
}

fn ports_of(rule: &Value) -> Vec<u64> {
    let mut ports: Vec<u64> = rule["ports"]
        .as_sequence()
        .map(|ps| ps.iter().map(|p| p["port"].as_u64().unwrap()).collect())
        .unwrap_or_default();
    ports.sort_unstable();
    ports
}

fn controller_policy(chart: &Chart) -> &Value {
    chart.one("NetworkPolicy", "wrapt-runner-controller")
}

#[tokio::test]
async fn the_served_archive_carries_the_link_service_template() {
    let api = Api::new().await;
    let files = chart_files(&api).await;
    let template = files
        .get("wrapt-runner/templates/link-service.yaml")
        .expect("link-service.yaml is in the served archive");
    assert!(template.contains("wrapt-runner-link"));
    // The rendering below runs on these served files, not on the sources.
    assert!(files.contains_key("wrapt-runner/templates/deployment.yaml"));
}

#[tokio::test]
async fn without_link_service_the_chart_renders_as_before() {
    let api = Api::new().await;
    let mut over = laptop_values("");
    over.push(("server", Value::String("https://core.wrapt.example".into())));
    over.retain(|(k, _)| *k != "wraptKey");
    let chart = chart_with(&api, "wrapt-runner-ci", &over).await;
    assert!(
        chart
            .objects
            .iter()
            .all(|o| o["metadata"]["name"] != "wrapt-runner-link"),
        "no link Service"
    );
    let argv = argv_of(&chart).join(" ");
    assert!(
        argv.contains("--server https://core.wrapt.example"),
        "{argv}"
    );
    assert!(!argv.contains("--wait-for-wrapt") && !argv.contains("--wrapt-key-file"));
    let deployment = chart.one("Deployment", "wrapt-runner");
    let container = &deployment["spec"]["template"]["spec"]["containers"][0];
    let ports: Vec<u64> = container["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|p| p["containerPort"].as_u64().unwrap())
        .collect();
    assert_eq!(ports, [8081, 8091], "no link port");
    assert!(
        chart.one("Secret", "wrapt-runner-pairing")["stringData"]
            .get("wrapt-key")
            .is_none()
    );
    let ingress = controller_policy(&chart)["spec"]["ingress"]
        .as_sequence()
        .unwrap();
    assert_eq!(
        ingress.len(),
        1,
        "only the thread pods may reach the runner"
    );
    assert!(!chart.rendered.contains("8097"));
}

#[tokio::test]
async fn with_link_service_the_agent_waits_for_wrapt_and_only_port_8097_opens() {
    let api = Api::new().await;
    let off = chart_with(&api, "wrapt-runner-ci", &{
        let mut v = laptop_values("");
        v.push(("server", Value::String("https://core.wrapt.example".into())));
        v
    })
    .await;
    let on = chart_with(&api, "wrapt-runner-ci", &laptop_values("LoadBalancer")).await;

    // The Deployment: wait mode, the key from the mounted Secret, no `--server`, port 8097.
    let argv = argv_of(&on);
    let joined = argv.join(" ");
    assert!(argv.contains(&"--wait-for-wrapt".to_owned()), "{joined}");
    let at = argv
        .iter()
        .position(|a| a == "--wrapt-key-file")
        .expect(&joined);
    assert_eq!(argv[at + 1], "/etc/wrapt-pairing/wrapt-key");
    assert!(!argv.contains(&"--server".to_owned()), "{joined}");
    let token_at = argv
        .iter()
        .position(|a| a == "--pairing-token-file")
        .unwrap();
    assert_eq!(argv[token_at + 1], "/etc/wrapt-pairing/token");
    assert!(!joined.contains("wrpt_pair_") && !joined.contains(WRAPT_KEY));
    let deployment = on.one("Deployment", "wrapt-runner");
    let container = &deployment["spec"]["template"]["spec"]["containers"][0];
    let link_port = container["ports"]
        .as_sequence()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "link")
        .expect("a container port named link");
    assert_eq!(link_port["containerPort"], 8097);

    // The Secret carries Wrapt's public key beside the token.
    let secret = on.one("Secret", "wrapt-runner-pairing");
    assert_eq!(secret["stringData"]["wrapt-key"], WRAPT_KEY);
    assert_eq!(secret["stringData"]["token"], "wrpt_pair_FICTIONAL");

    // The Service: LoadBalancer, only 8097, selecting only the runner pod.
    let service = on.one("Service", "wrapt-runner-link");
    assert_eq!(service["spec"]["type"], "LoadBalancer");
    let service_ports = service["spec"]["ports"].as_sequence().unwrap();
    assert_eq!(service_ports.len(), 1);
    assert_eq!(service_ports[0]["port"], 8097);
    assert_eq!(service_ports[0]["protocol"], "TCP");
    let selector = service["spec"]["selector"].as_mapping().unwrap();
    assert_eq!(selector.len(), 1);
    assert_eq!(
        service["spec"]["selector"]["app.kubernetes.io/name"],
        "wrapt-runner"
    );
    assert!(
        service["spec"].get("externalTrafficPolicy").is_none()
            && service["spec"].get("loadBalancerSourceRanges").is_none()
    );
    // The forward Service is unchanged.
    assert_eq!(
        on.one("Service", "wrapt-runner-forward"),
        off.one("Service", "wrapt-runner-forward")
    );

    // The controller policy adds only TCP 8097 ingress, from any source; the threads' policy and
    // the egress are unchanged.
    let ingress = controller_policy(&on)["spec"]["ingress"]
        .as_sequence()
        .unwrap();
    assert_eq!(ingress.len(), 2);
    assert_eq!(&ingress[0], &controller_policy(&off)["spec"]["ingress"][0]);
    assert_eq!(ports_of(&ingress[1]), [8097]);
    assert_eq!(ingress[1]["ports"][0]["protocol"], "TCP");
    assert!(ingress[1].get("from").is_none(), "any source");
    assert_eq!(
        controller_policy(&on)["spec"]["egress"],
        controller_policy(&off)["spec"]["egress"]
    );
    assert_eq!(
        on.one("NetworkPolicy", "wrapt-runner-threads"),
        off.one("NetworkPolicy", "wrapt-runner-threads")
    );
    // 8097 appears nowhere else in the chart's objects.
    let others: Vec<&Value> = on
        .objects
        .iter()
        .filter(|o| {
            ![
                "wrapt-runner-link",
                "wrapt-runner-controller",
                "wrapt-runner",
            ]
            .contains(&o["metadata"]["name"].as_str().unwrap_or_default())
        })
        .collect();
    assert!(!serde_norway::to_string(&others).unwrap().contains("8097"));
}

#[tokio::test]
async fn the_link_service_type_is_the_value_given() {
    let api = Api::new().await;
    let chart = chart_with(&api, "wrapt-runner-ci", &laptop_values("NodePort")).await;
    assert_eq!(
        chart.one("Service", "wrapt-runner-link")["spec"]["type"],
        "NodePort"
    );
}

// --- the Helm line -----------------------------------------------------------------------------

async fn k8s_api(change: impl FnOnce(&mut PairingSettings)) -> Api {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    // Only what the Kubernetes choice needs.
    s.runner_binary_url = None;
    s.runner_binary_sha256 = None;
    s.runner_image = Some(RUNNER_IMAGE.to_owned());
    s.thread_image = Some(THREAD_IMAGE.to_owned());
    change(&mut s);
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    Api::over(fx).await
}

async fn helm_as(api: &Api, session: &str, body: Json, key: Option<&str>) -> Reply {
    let headers: Vec<(&str, &str)> = key.map(|k| ("Idempotency-Key", k)).into_iter().collect();
    api.call_as_session(session, "POST", HELM, HELM, &headers, Some(body))
        .await
}

#[tokio::test]
async fn kubernetes_needs_only_the_runner_image_the_thread_image_and_the_address() {
    let api = k8s_api(|_| {}).await;
    let options = api
        .call_as_session("sess-admin", "GET", OPTIONS, OPTIONS, &[], None)
        .await;
    let kubernetes = options.body["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["choice"] == "kubernetes")
        .unwrap();
    assert_eq!(kubernetes["available"], true, "{}", options.body);
    // The Helm route works while OV4b's token route still needs the installer inputs.
    let r = helm_as(&api, "sess-admin", json!({"name": "k8s-1"}), None).await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = api
        .call_as_session("sess-admin", "POST", TOKENS, TOKENS, &[], Some(json!({})))
        .await;
    assert_eq!(r.status, 503, "{}", r.body);
    assert_eq!(r.reason(), "pairing_unavailable");
}

#[tokio::test]
async fn the_helm_line_never_contains_the_token_and_the_token_claims_once() {
    let api = k8s_api(|_| {}).await;
    let fx = &api.fx;
    let r = helm_as(&api, "sess-admin", json!({"name": "k8s-1"}), None).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.header("cache-control"), "no-store");
    let token = r.body["token"].as_str().unwrap().to_owned();
    assert!(token.starts_with("wrpt_pair_"));
    assert!(r.body["expires_at"].is_string());
    let line = r.body["helm_command"].as_str().unwrap();
    assert_eq!(
        line,
        format!(
            "helm install wrapt-runner-k8s-1 https://wrapt.example/runner/chart.tgz \
             --namespace wrapt-runner-k8s-1 --create-namespace \
             --set server=https://core.wrapt.example --set image={RUNNER_IMAGE} \
             --set threadImage={THREAD_IMAGE} --set-file pairingToken=wrapt-pairing-token"
        )
    );
    assert!(!line.contains(&token) && !line.contains("wrpt_pair_"));
    assert!(!r.body["cloud_init"].is_string(), "no Docker block here");

    let audit = super::runner_pairing::audit_rows(fx, "threads.runner_pairing_token_created").await;
    assert_eq!(audit.len(), 1, "{audit:?}");
    assert!(!audit[0].1.contains(&token));

    let key = MachineKey::generate().unwrap();
    let parsed = PairingToken::parse(&token).unwrap();
    let first = post_claim(fx, &claim_for(fx, &key, &parsed, &meta()), "198.51.100.7").await;
    assert_eq!(first.status, 200, "{}", first.body);
    let other = MachineKey::generate().unwrap();
    let second = post_claim(fx, &claim_for(fx, &other, &parsed, &meta()), "198.51.100.8").await;
    assert_eq!(second.status, 401, "{}", second.body);
}

#[tokio::test]
async fn the_helm_route_names_the_first_missing_setting() {
    type Change = Box<dyn Fn(&mut PairingSettings)>;
    let cases: Vec<(Change, &str)> = vec![
        (
            Box::new(|s| {
                s.core_url = None;
                s.runner_image = None;
                s.thread_image = None;
            }),
            // OV4d2: without `core_url` Wrapt is on a computer, the laptop line needs no address.
            "runner_image",
        ),
        (
            Box::new(|s| {
                s.runner_image = None;
                s.thread_image = None;
            }),
            "runner_image",
        ),
        (Box::new(|s| s.thread_image = None), "thread_image"),
    ];
    for (change, missing) in cases {
        let api = k8s_api(change).await;
        let r = helm_as(&api, "sess-admin", json!({"name": "k8s-1"}), None).await;
        assert_eq!(r.status, 503, "{missing}: {}", r.body);
        assert_eq!(r.reason(), "pairing_unavailable");
        assert!(
            r.body.to_string().contains(missing),
            "{missing}: {}",
            r.body
        );
        assert_eq!(
            count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
            0,
            "no token is issued"
        );
    }
}

#[tokio::test]
async fn the_helm_route_is_for_admins_with_a_recent_sign_in_and_checks_the_name() {
    let api = k8s_api(|_| {}).await;
    for session in ["sess-ann", "sess-admin-old"] {
        let r = helm_as(&api, session, json!({"name": "k8s-1"}), None).await;
        assert_eq!(r.status, 403, "{session}: {}", r.body);
    }
    let agent = api
        .call(
            "tok-agent",
            "POST",
            HELM,
            HELM,
            &[],
            Some(json!({"name": "k8s-1"})),
        )
        .await;
    assert_eq!(agent.status, 403, "{}", agent.body);
    let r = helm_as(&api, "sess-admin", json!({"name": "Not A Name"}), None).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        count(&api.fx, "SELECT count(*) FROM threads.runner_pairing_token").await,
        0
    );
    // Without a name the line still installs; the profile is named from the cluster.
    let r = helm_as(&api, "sess-admin", json!({}), None).await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert!(r.body["helm_command"].as_str().unwrap().starts_with(
        "helm install wrapt-runner https://wrapt.example/runner/chart.tgz --namespace wrapt-runner "
    ));
}

#[tokio::test]
async fn the_idempotency_layer_keeps_neither_the_helm_token_nor_its_line() {
    let mut fx = Fx::new().await;
    let mut s = fx.deps.pairing.settings().clone();
    s.runner_image = Some(RUNNER_IMAGE.to_owned());
    fx.deps.pairing = Arc::new(PairingRuntime::new(s));
    let api = Api::over_with_idempotency(fx).await;
    let first = helm_as(&api, "sess-admin", json!({"name": "k8s-1"}), Some("helm-1")).await;
    assert_eq!(first.status, 201, "{}", first.body);
    let token = first.body["token"].as_str().unwrap().to_owned();
    let again = helm_as(&api, "sess-admin", json!({"name": "k8s-1"}), Some("helm-1")).await;
    assert_eq!(again.status, 409, "{}", again.body);
    assert!(!again.body.to_string().contains(&token));
    assert!(!again.body.to_string().contains("helm install"));
    let stored: Vec<String> = sqlx::query_scalar("SELECT i::text FROM api.idempotency i")
        .fetch_all(api.fx.test.admin())
        .await
        .unwrap();
    assert!(!stored.is_empty());
    assert!(
        stored
            .iter()
            .all(|row| !row.contains(&token) && !row.contains("helm install")),
        "{stored:?}"
    );
}
