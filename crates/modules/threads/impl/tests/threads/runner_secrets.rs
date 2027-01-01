//! OS4b-4 D3: the delivery of `store:NAME` secrets to a controller. The route-level guard (only a
//! listed control-plane account) is tested over HTTP in `crates/apps/app/tests`.

use serde_json::json;
use wrapt_core::Timestamp;
use wrapt_threads::runner::{MAX_OPERATION, NewProfile, TTL, create_profile};
use wrapt_threads::sandbox::{self, InternalError};
use wrapt_threads_api::AllowedFor;
use wrapt_threads_api::internal::{CommandsQuery, InternalErrorCode};

use super::support::*;

const VALUE: &str = "ghp_fictionalMARKERvalue0123456789";

fn profile(name: &str, refs: serde_json::Value) -> NewProfile {
    NewProfile {
        name: name.to_owned(),
        kind: "k8s".to_owned(),
        config: json!({"namespace": name}),
        secret_refs: refs,
        capabilities: json!({"docker_in_thread": "unprivileged"}),
        backend_identity: Some(format!("k8s:test/{name}")),
        allowed_for: AllowedFor::default(),
        enabled: true,
        by: None,
    }
}

async fn fixture() -> Fx {
    let fx = Fx::new().await;
    // These tests count lease rows: none is held before a control plane polls.
    fx.no_lease("default").await;
    create_profile(
        &fx.deps,
        &profile(
            "lima",
            json!({"kubeconfig": "store:kube", "x": "env:OTHER"}),
        ),
    )
    .await
    .unwrap();
    create_profile(
        &fx.deps,
        &profile("plain", json!({"kubeconfig": "env:KUBE"})),
    )
    .await
    .unwrap();
    fx.secrets.put("lima", "kube", VALUE);
    fx.secrets.put("lima", "unreferenced", VALUE);
    fx.secrets.put("plain", "kube", VALUE);
    fx
}

async fn deliver(
    fx: &Fx,
    profile: &str,
    secret: &str,
    owner: Option<&str>,
) -> Result<String, InternalError> {
    sandbox::runner_secret(&fx.deps, profile, secret, owner, "plane", true)
        .await
        .map(|d| d.value.expose().to_owned())
}

async fn leases(fx: &Fx) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT to_jsonb(l) FROM threads.runner_lease l ORDER BY profile")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

/// The leases without the note about who waits for them: owner, epoch, fence and times.
fn without_note(rows: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let mut rows = rows.to_vec();
    for row in &mut rows {
        let row = row.as_object_mut().unwrap();
        for column in [
            "waiting_owner",
            "waiting_since",
            "waiting_seen",
            "waiting_ended",
        ] {
            row.remove(column).expect(column);
        }
    }
    rows
}

/// The note: who waits, since when, when it was last seen (in microseconds, as the database keeps
/// them), and whether its machine showed that the holder has ended.
type Note = (Option<String>, Option<i64>, Option<i64>, Option<bool>);

async fn note(fx: &Fx, profile: &str) -> Note {
    let (owner, since, seen, ended): (_, Option<Timestamp>, Option<Timestamp>, _) = sqlx::query_as(
        "SELECT waiting_owner, waiting_since, waiting_seen, waiting_ended
         FROM threads.runner_lease WHERE profile = $1",
    )
    .bind(profile)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let micros = |t: Timestamp| t.as_microsecond();
    (owner, since.map(micros), seen.map(micros), ended)
}

async fn hold(fx: &Fx, profile: &str, owner: &str) {
    sandbox::commands_as(
        &fx.deps,
        &CommandsQuery {
            runner: Some(profile.to_owned()),
            owner: Some(owner.to_owned()),
            ..CommandsQuery::default()
        },
        "plane",
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn a_referenced_secret_is_delivered_without_touching_the_lease() {
    let fx = fixture().await;
    let before = leases(&fx).await;
    assert_eq!(
        deliver(&fx, "lima", "kube", Some("o1")).await.unwrap(),
        VALUE
    );
    assert_eq!(deliver(&fx, "lima", "kube", None).await.unwrap(), VALUE);
    assert_eq!(leases(&fx).await, before, "no lease row was created");
    // The store is opened under the controller's service account (M3).
    let opens = fx.secrets.opens();
    assert_eq!(opens.len(), 2);
    assert!(opens.iter().all(|(p, n, k)| p == "lima"
        && n == "kube"
        && *k == wrapt_core::principal::PrincipalKind::ServiceAccount));
}

#[tokio::test]
async fn only_a_referenced_name_of_an_existing_profile_is_delivered() {
    let fx = fixture().await;
    // Set but not referenced by `store:`: never delivered.
    for (p, s) in [
        ("lima", "unreferenced"),
        ("plain", "kube"),
        ("lima", "other"),
        ("lima", "Kube"),
        ("nobody", "kube"),
    ] {
        let e = deliver(&fx, p, s, Some("o1")).await.unwrap_err();
        assert_eq!(e.code, InternalErrorCode::NotFound, "{p}/{s}");
    }
    // `x` references env:, so its name is not a store name either.
    assert!(fx.secrets.opens().is_empty(), "the store is not even asked");
    // Referenced but not set: 404 too.
    fx.secrets.put("lima", "kube", VALUE);
    let fx2 = Fx::new().await;
    create_profile(
        &fx2.deps,
        &profile("lima", json!({"kubeconfig": "store:kube"})),
    )
    .await
    .unwrap();
    let e = deliver(&fx2, "lima", "kube", Some("o1")).await.unwrap_err();
    assert_eq!(e.code, InternalErrorCode::NotFound);
}

#[tokio::test]
async fn another_live_owner_is_409_and_the_lease_is_unchanged() {
    let fx = fixture().await;
    hold(&fx, "lima", "o1").await;
    let before = leases(&fx).await;
    assert_eq!(before.len(), 1);
    let e = deliver(&fx, "lima", "kube", None).await.unwrap_err();
    assert_eq!(
        e.code,
        InternalErrorCode::RunnerOwned,
        "the legacy owner is another owner"
    );
    assert_eq!(
        leases(&fx).await,
        before,
        "without an id it is not noted as the one who waits"
    );
    let e = deliver(&fx, "lima", "kube", Some("o2")).await.unwrap_err();
    assert_eq!(e.code, InternalErrorCode::RunnerOwned);
    let refused = leases(&fx).await;
    assert_eq!(without_note(&refused), without_note(&before));
    let now = Some(fx.now().as_microsecond());
    assert_eq!(
        note(&fx, "lima").await,
        (Some("o2".to_owned()), now, now, Some(false)),
        "the refused one waits, and nothing shows that the holder has ended"
    );
    assert!(fx.secrets.opens().is_empty());
    // The same owner id is served, and the call renews nothing and changes no note.
    assert_eq!(
        deliver(&fx, "lima", "kube", Some("o1")).await.unwrap(),
        VALUE
    );
    assert_eq!(leases(&fx).await, refused);
    // Another profile's lease is no obstacle.
    hold(&fx, "plain", "o9").await;
    assert_eq!(
        deliver(&fx, "lima", "kube", Some("o1")).await.unwrap(),
        VALUE
    );
}

#[tokio::test]
async fn an_expired_lease_is_served_only_after_the_longest_operation() {
    let fx = fixture().await;
    hold(&fx, "lima", "o1").await;
    let before = leases(&fx).await;
    let over = TTL + MAX_OPERATION;
    let secs = i64::try_from(over.as_secs()).unwrap();
    // Past the TTL but within MAX_OPERATION the former owner may still have a call in flight.
    fx.advance(i64::try_from(TTL.as_secs()).unwrap() + 1);
    let since = Some(fx.now().as_microsecond());
    let e = deliver(&fx, "lima", "kube", Some("o2")).await.unwrap_err();
    assert_eq!(e.code, InternalErrorCode::RunnerOwned);
    fx.advance(secs - i64::try_from(TTL.as_secs()).unwrap() - 2);
    let seen = Some(fx.now().as_microsecond());
    let e = deliver(&fx, "lima", "kube", Some("o2")).await.unwrap_err();
    assert_eq!(e.code, InternalErrorCode::RunnerOwned, "one second short");
    let refused = leases(&fx).await;
    assert_eq!(without_note(&refused), without_note(&before));
    assert_eq!(
        note(&fx, "lima").await,
        (Some("o2".to_owned()), since, seen, Some(false)),
        "it waits since its first refused request"
    );
    fx.advance(3);
    assert_eq!(
        deliver(&fx, "lima", "kube", Some("o2")).await.unwrap(),
        VALUE
    );
    assert_eq!(
        leases(&fx).await,
        refused,
        "a takeover is the poll's job, not the delivery's"
    );
}
