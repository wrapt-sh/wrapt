//! OV4g task 5: a restored copy aligns its runner pairings with the direction
//! it runs in (`after_move_restore`): a server that has a stable address takes the runners'
//! dials, a computer dials them.

use serde_json::Value;
use uuid::Uuid;
use wrapt_runner_link::AcceptedState;

use super::runner_link_hub::{World, core_url, dial_in, dials_api, until, wrapt_peer};
use super::runner_pairing::audit_rows;
use super::runner_pairing_guard::{Pairing, confirmed, paired};
use super::support::http::Api;
use super::support::*;

const ACTION: &str = "threads.runner_link_moved";

async fn restore(fx: &Fx) {
    fx.service
        .after_move_restore(&fx.cx(admin(1)))
        .await
        .unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct Link {
    direction: Option<String>,
    address: Option<String>,
    state: Option<String>,
    detail: Option<String>,
    acked: bool,
    to: Option<String>,
}

type LinkRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    Option<String>,
);

async fn link(fx: &Fx, id: Uuid) -> Link {
    let (direction, address, state, detail, acked, to): LinkRow = sqlx::query_as(
        "SELECT link_direction, link_address, link_state, link_detail,
                moved_acked_at IS NOT NULL, moved_to
         FROM threads.runner_pairing WHERE id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    Link {
        direction,
        address,
        state,
        detail,
        acked,
        to,
    }
}

async fn changed_at(fx: &Fx, id: Uuid) -> Option<String> {
    let at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT link_changed_at FROM threads.runner_pairing WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    at.map(|t| t.as_microsecond().to_string())
}

/// Sets the columns a pairing that was linked before the move has.
async fn set(
    fx: &Fx,
    id: Uuid,
    direction: &str,
    link_address: Option<&str>,
    address: Option<&str>,
) {
    sqlx::query(
        "UPDATE threads.runner_pairing
            SET link_direction = $2, link_address = $3, address = $4,
                link_state = 'connected', link_detail = '2',
                moved_acked_at = now(), moved_to = 'https://elsewhere.example'
          WHERE id = $1",
    )
    .bind(id)
    .bind(direction)
    .bind(link_address)
    .bind(address)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn pairing_ids(rows: &[(String, String)]) -> Vec<String> {
    rows.iter()
        .map(|(_, details)| {
            let v: Value = serde_json::from_str(details).unwrap();
            v["pairing"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn move_to_a_server_turns_wrapt_dials_into_runner_dials_and_the_hub_links_a_runner_that_dials()
 {
    // The default fixture has `[threads.pairing] core_url`, so the target is `runner_dials`.
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    set(fx, p.id, "wrapt_dials", Some("192.0.2.10:8097"), None).await;
    let pending = paired(&api).await;
    set(fx, pending.id, "wrapt_dials", Some("192.0.2.11:8097"), None).await;
    sqlx::query(
        "UPDATE threads.runner_pairing SET moved_acked_at = NULL, moved_to = NULL WHERE id = $1",
    )
    .bind(pending.id)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let pending_before = link(fx, pending.id).await;

    restore(fx).await;

    assert_eq!(
        link(fx, p.id).await,
        Link {
            direction: Some("runner_dials".to_owned()),
            address: Some("192.0.2.10:8097".to_owned()),
            state: Some("waiting".to_owned()),
            detail: Some("moved".to_owned()),
            acked: false,
            to: None,
        }
    );
    // A pending pairing is left as it is.
    assert_eq!(link(fx, pending.id).await, pending_before);
    let audit = audit_rows(fx, ACTION).await;
    assert_eq!(pairing_ids(&audit), vec![p.id.to_string()], "{audit:?}");
    assert!(!audit[0].1.contains("BEGIN") && !audit[0].1.contains("ssh-ed25519"));

    // The hub's acceptor now links the machine, which dials with the key of the pairing.
    let world = World::new().await;
    let _hub = world.hub(fx, &[1, 2]).await;
    let core = core_url(fx).await;
    let wrapt = wrapt_peer(fx).await;
    let (_, _, state) = dial_in(&core, &p.machine.key, wrapt, &p.id.to_string(), &[1, 2])
        .await
        .unwrap();
    assert_eq!(state, AcceptedState::Confirmed);
    until("connected", || async {
        (link(fx, p.id).await.state.as_deref() == Some("connected")).then_some(())
    })
    .await;
    world.stop().await;
}

#[tokio::test]
async fn move_to_a_server_twice_changes_nothing_more() {
    let api = Api::new().await;
    let fx = &api.fx;
    let p = confirmed(&api).await;
    set(fx, p.id, "wrapt_dials", Some("192.0.2.10:8097"), None).await;
    restore(fx).await;
    let first = link(fx, p.id).await;
    let at = changed_at(fx, p.id).await;
    restore(fx).await;
    assert_eq!(link(fx, p.id).await, first);
    assert_eq!(changed_at(fx, p.id).await, at);
    assert_eq!(audit_rows(fx, ACTION).await.len(), 1);
}

/// A computer target: no `core_url`, `wrapt_dials`.
async fn computer() -> Api {
    dials_api().await
}

async fn pair_confirmed(api: &Api) -> Pairing {
    confirmed(api).await
}

#[tokio::test]
async fn move_to_a_computer_dials_a_runner_with_a_known_address_and_flags_the_rest() {
    let api = computer().await;
    let fx = &api.fx;
    // Four runners that dialed the old server; three have an address Wrapt can use.
    let by_address = pair_confirmed(&api).await;
    set(
        fx,
        by_address.id,
        "runner_dials",
        None,
        Some("198.51.100.21:9000"),
    )
    .await;
    let by_link = pair_confirmed(&api).await;
    set(
        fx,
        by_link.id,
        "runner_dials",
        Some("198.51.100.22:8097"),
        None,
    )
    .await;
    let by_cloud = pair_confirmed(&api).await;
    set(fx, by_cloud.id, "runner_dials", None, None).await;
    let server = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, public_ipv4, tag, created_at, updated_at)
         VALUES ($1, 'digitalocean', 'cloud-one', 'fra1', 's-2vcpu-4gb', 'running',
                 '203.0.113.9', 'tag-one', now(), now())",
    )
    .bind(server)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, $3, 'docker:cloud.example', now())",
    )
    .bind(server)
    .bind(&by_cloud.profile)
    .bind(by_cloud.fingerprint())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let unknown = pair_confirmed(&api).await;
    set(fx, unknown.id, "runner_dials", None, None).await;
    let pending = paired(&api).await;
    set(fx, pending.id, "runner_dials", None, None).await;
    let pending_before = link(fx, pending.id).await;

    restore(fx).await;

    let dialed = |address: &str| Link {
        direction: Some("wrapt_dials".to_owned()),
        address: Some(address.to_owned()),
        state: Some("waiting".to_owned()),
        detail: Some("moved".to_owned()),
        acked: false,
        to: None,
    };
    assert_eq!(link(fx, by_address.id).await, dialed("198.51.100.21:9000"));
    assert_eq!(link(fx, by_link.id).await, dialed("198.51.100.22:8097"));
    assert_eq!(link(fx, by_cloud.id).await, dialed("203.0.113.9:8097"));
    assert_eq!(
        link(fx, unknown.id).await,
        Link {
            direction: Some("runner_dials".to_owned()),
            address: None,
            state: Some("unreachable".to_owned()),
            detail: Some("needs_relay".to_owned()),
            acked: false,
            to: None,
        }
    );
    assert_eq!(link(fx, pending.id).await, pending_before);

    let audit = audit_rows(fx, ACTION).await;
    let mut audited = pairing_ids(&audit);
    audited.sort();
    let mut want: Vec<String> = [&by_address, &by_link, &by_cloud, &unknown]
        .iter()
        .map(|p| p.id.to_string())
        .collect();
    want.sort();
    assert_eq!(audited, want, "{audit:?}");

    // A second run changes nothing and audits nothing.
    let at = changed_at(fx, unknown.id).await;
    restore(fx).await;
    assert_eq!(link(fx, by_cloud.id).await, dialed("203.0.113.9:8097"));
    assert_eq!(changed_at(fx, unknown.id).await, at);
    assert_eq!(audit_rows(fx, ACTION).await.len(), 4);
}

#[tokio::test]
async fn move_to_a_computer_ignores_a_cloud_server_that_is_gone() {
    let api = computer().await;
    let fx = &api.fx;
    let p = pair_confirmed(&api).await;
    set(fx, p.id, "runner_dials", None, None).await;
    let server = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.cloud_server
            (id, provider, name, region, size, state, public_ipv4, tag, created_at, updated_at)
         VALUES ($1, 'digitalocean', 'cloud-gone', 'fra1', 's-2vcpu-4gb', 'destroyed',
                 '203.0.113.10', 'tag-gone', now(), now())",
    )
    .bind(server)
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.cloud_server_member
            (server_id, profile, fingerprint, backend_identity, added_at)
         VALUES ($1, $2, $3, 'docker:cloud.example', now())",
    )
    .bind(server)
    .bind(&p.profile)
    .bind(p.fingerprint())
    .execute(fx.test.admin())
    .await
    .unwrap();
    restore(fx).await;
    let after = link(fx, p.id).await;
    assert_eq!(after.direction.as_deref(), Some("runner_dials"));
    assert_eq!(after.state.as_deref(), Some("unreachable"));
    assert_eq!(after.detail.as_deref(), Some("needs_relay"));
}
