//! OV4d M5 (plan 2026-12-03, D3 and D6): the runner chart's namespaced Role holds exactly what
//! the `KubeOps` implementation calls. The table of calls sits beside the trait
//! (`k8s::api::KUBE_CALLS`); this file checks it twice. First against the real client: every
//! `KubeOps` method runs against a fake API server and each request it sends must be a row of
//! the table (and every row but the documented alternative must be sent). Then against the Role's
//! rule list (`chart-role-rules.tsv`, which the threads crate's chart test compares with the
//! rendered Role): every call is granted, nothing is granted beyond the table and the documented
//! extras, and no rule uses a wildcard.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use k8s_openapi::api::core::v1::{ConfigMap, PersistentVolumeClaim, Pod};
use wrapt_sandbox::{
    k8s::{
        api::{
            KUBE_CALLS, KubeCall, KubeOps, NAMESPACE_OBJECT_CALLS, ROLE_EXTRAS, VolumeSnapshotSpec,
        },
        client::KubeClient,
    },
    local::guest::GuestOp,
};

use crate::fake_kube_api::{FakeKubeApi, Seen};

type Row = (String, String, String);

fn rows(calls: &[KubeCall]) -> BTreeSet<Row> {
    calls
        .iter()
        .map(|c| (c.group.to_owned(), c.resource.to_owned(), c.verb.to_owned()))
        .collect()
}

/// The RBAC attributes of one request: the API group, the resource (with its subresource) and
/// the verb, as an authorizer sees them. `None` for a non-resource URL such as `/version`.
fn attributes(seen: &Seen, namespace: &str) -> Option<Row> {
    let (group, rest) = if let Some(rest) = seen.path.strip_prefix("/api/v1/") {
        (String::new(), rest.to_owned())
    } else {
        let rest = seen.path.strip_prefix("/apis/")?;
        let (group, rest) = rest.split_once('/')?;
        let (_version, rest) = rest.split_once('/')?;
        (group.to_owned(), rest.to_owned())
    };
    let rest = rest.strip_prefix("namespaces/")?;
    let Some((name, rest)) = rest.split_once('/') else {
        // `/api/v1/namespaces/<name>`: the namespace object itself.
        assert_eq!(rest, namespace);
        return Some((group, "namespaces".into(), "get".into()));
    };
    assert_eq!(name, namespace, "{seen:?}: a call outside the namespace");
    let mut parts = rest.split('/');
    let resource = parts.next().unwrap();
    let object = parts.next();
    let subresource = parts.next();
    let resource = match subresource {
        Some(sub) => format!("{resource}/{sub}"),
        None => resource.to_owned(),
    };
    let verb = match (seen.method.as_str(), object) {
        ("GET", Some(_)) => "get",
        ("GET", None) if seen.query.contains("watch=true") => "watch",
        ("GET", None) => "list",
        ("POST", None) => "create",
        ("DELETE", _) => "delete",
        ("PATCH", _) => "patch",
        other => panic!(
            "a request the table does not model: {other:?} {}",
            seen.path
        ),
    };
    Some((group, resource, verb.to_owned()))
}

/// Runs every `KubeOps` method (and the clock read) once; the answers do not matter.
async fn drive(client: &KubeClient) {
    let _ = client.server_time().await;
    let _ = client.namespace_uid().await;
    let _ = client.create_config_map(ConfigMap::default()).await;
    let _ = client.get_config_map("c").await;
    let _ = client.list_config_maps("a=b").await;
    let _ = client.delete_config_map("c").await;
    let _ = client.create_pvc(PersistentVolumeClaim::default()).await;
    let _ = client.get_pvc("p").await;
    let _ = client.list_pvcs("a=b").await;
    let _ = client.delete_pvc("p").await;
    let _ = client
        .patch_pvc_annotations("p", "1", [("k".to_owned(), Some("v".to_owned()))].into())
        .await;
    let _ = client.create_pod(Pod::default()).await;
    let _ = client.get_pod("t").await;
    let _ = client.list_pods("a=b").await;
    let _ = client.delete_pod("t", 5).await;
    let _ = client
        .create_snapshot(VolumeSnapshotSpec {
            name: "s".into(),
            labels: Default::default(),
            annotations: Default::default(),
            source_pvc: "p".into(),
            class: Some("c".into()),
        })
        .await;
    let _ = client.get_snapshot("s").await;
    let _ = client.list_snapshots("a=b").await;
    let _ = client.delete_snapshot("s").await;
    let _ = client.exec("t", &GuestOp::IsAttached, None).await;
    let _ = client.exec_stream("t", &GuestOp::IsAttached).await;
}

#[tokio::test]
async fn k8s_every_call_the_client_makes_is_a_row_of_the_table() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let namespace = "wrapt-runner-test";
    let api = FakeKubeApi::start(namespace, Some("5c2f1d6e-0000-4000-8000-000000000001")).await;
    let (client, _endpoint) = KubeClient::connect_with(Some(&api.kubeconfig()), None, namespace)
        .await
        .unwrap();
    drive(&client).await;

    let table: BTreeSet<Row> = rows(KUBE_CALLS)
        .into_iter()
        .chain(rows(NAMESPACE_OBJECT_CALLS))
        .collect();
    let mut made = BTreeSet::new();
    for seen in api.seen() {
        match attributes(&seen, namespace) {
            Some(row) => {
                assert!(
                    table.contains(&row),
                    "the client calls {row:?}, which the table in k8s/api.rs does not list"
                );
                made.insert(row);
            }
            None => assert_eq!(seen.path, "/version", "an unexpected non-resource request"),
        }
    }
    // A row nobody calls is a permission nobody needs: only the documented alternative may be
    // unused (the exec upgrade is authorized as `get` or `create` depending on the API server).
    let unused: Vec<&Row> = table.iter().filter(|row| !made.contains(*row)).collect();
    assert_eq!(
        unused,
        [&("".to_owned(), "pods/exec".to_owned(), "create".to_owned())],
        "table rows the client never calls"
    );
}

/// The rules file of the chart's Role: one line per resource, `group<TAB>resource<TAB>verbs`.
fn role_rows() -> (BTreeSet<Row>, String) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../modules/threads/impl/assets/runner/chart-role-rules.tsv");
    let text = std::fs::read_to_string(&path).unwrap();
    let mut out = BTreeSet::new();
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let columns: Vec<&str> = line.trim_end().split('\t').collect();
        assert_eq!(
            columns.len(),
            3,
            "a rule has a group, a resource and verbs: {line:?}"
        );
        for verb in columns[2].split(',') {
            out.insert((
                columns[0].to_owned(),
                columns[1].to_owned(),
                verb.to_owned(),
            ));
        }
    }
    (out, text)
}

#[test]
fn k8s_the_role_covers_every_call_and_grants_nothing_else() {
    let (role, text) = role_rows();
    let calls = rows(KUBE_CALLS);
    let extras = rows(ROLE_EXTRAS);
    let missing: Vec<&Row> = calls.difference(&role).collect();
    assert!(
        missing.is_empty(),
        "the Role lacks what the client calls: {missing:?}"
    );
    let allowed: BTreeSet<Row> = calls.union(&extras).cloned().collect();
    let beyond: Vec<&Row> = role.difference(&allowed).collect();
    assert!(
        beyond.is_empty(),
        "the Role grants what neither the client nor the documented extras need: {beyond:?}"
    );
    assert!(
        !text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .any(|l| l.contains('*')),
        "no wildcard in any rule"
    );
    // The namespace object is read through the ClusterRole bound by a RoleBinding, never by the
    // namespaced Role: `namespaces` is not a namespaced resource.
    assert!(role.iter().all(|(_, resource, _)| resource != "namespaces"));
    assert_eq!(
        rows(NAMESPACE_OBJECT_CALLS),
        BTreeSet::from([("".to_owned(), "namespaces".to_owned(), "get".to_owned())])
    );
}

#[test]
fn k8s_the_extras_are_read_only_and_documented() {
    assert!(!ROLE_EXTRAS.is_empty());
    for extra in ROLE_EXTRAS {
        assert_eq!(
            extra.verb, "get",
            "an extra permission is read-only: {extra:?}"
        );
    }
    assert!(rows(ROLE_EXTRAS).is_disjoint(&rows(KUBE_CALLS)));
}
