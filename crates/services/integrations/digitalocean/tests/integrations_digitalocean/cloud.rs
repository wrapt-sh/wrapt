//! Who may use a connection (plan D2, B2): a user connection only by its owner, an org
//! connection by any admin, the system actor only the connection it is given, and the check
//! runs before the provider is called.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{World, ada, ben};
use wrapt_integrations_api::domain::{
    CallCtx, CloudError, CloudServers, CreateServer, NoCloudServers,
};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};

fn request() -> CreateServer {
    CreateServer::new(
        "runner-one",
        "fra1",
        "s-2vcpu-4gb",
        "#cloud-config\n",
        vec!["wrapt-runner".to_owned()],
    )
}

#[tokio::test]
async fn providers_lists_digitalocean_with_both_scopes() {
    let world = World::new().await;
    let providers = world.cloud().providers();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].id, "digitalocean");
    assert_eq!(providers[0].name, "DigitalOcean");
    assert_eq!(providers[0].scopes, vec![ScopeKind::Org, ScopeKind::User]);
}

#[tokio::test]
async fn a_user_connection_is_usable_only_by_its_owner() {
    let world = World::new().await;
    let (mine, _) = world.add_connection(ScopeKind::User, Some(ada()), Status::Active, "Ada");
    let cloud = world.cloud();

    cloud
        .may_use(&CallCtx::Person(ada()), mine)
        .await
        .expect("owner");
    cloud
        .choices(&CallCtx::Person(ada()), mine)
        .await
        .expect("owner choices");

    for other in [CallCtx::Person(ben())] {
        assert_eq!(cloud.may_use(&other, mine).await, Err(CloudError::NotYours));
        assert_eq!(
            cloud.choices(&other, mine).await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.create(&other, mine, request()).await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.find_by_tag(&other, mine, "t").await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.get(&other, mine, "1").await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.destroy(&other, mine, "1").await.unwrap_err(),
            CloudError::NotYours
        );
    }
    // Nothing reached the provider for the refused calls (only the owner's one choices call).
    let api: Vec<_> = world
        .fake
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/v2/"))
        .collect();
    assert_eq!(
        api.len(),
        2,
        "regions and sizes of the owner's call: {api:?}"
    );
}

#[tokio::test]
async fn the_system_actor_may_use_only_the_connection_it_is_given() {
    let world = World::new().await;
    let (named, _) = world.add_connection(ScopeKind::User, Some(ada()), Status::Active, "Ada");
    let (other_user, _) = world.add_connection(ScopeKind::User, Some(ben()), Status::Active, "Ben");
    let (org, _) = world.org_connection();
    let cloud = world.cloud();
    let system = CallCtx::System { connection: named };

    // A server row names Ada's own connection: the job may use it, though Ada is not acting.
    cloud
        .may_use(&system, named)
        .await
        .expect("the named connection");
    cloud
        .choices(&system, named)
        .await
        .expect("choices of the named connection");

    // Nothing else, not another admin's connection and not even an org one.
    for conn in [other_user, org] {
        assert_eq!(
            cloud.may_use(&system, conn).await,
            Err(CloudError::NotYours)
        );
        assert_eq!(
            cloud.destroy(&system, conn, "1").await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.get(&system, conn, "1").await.unwrap_err(),
            CloudError::NotYours
        );
        assert_eq!(
            cloud.find_by_tag(&system, conn, "t").await.unwrap_err(),
            CloudError::NotYours
        );
    }
}

#[tokio::test]
async fn an_org_connection_is_usable_by_any_admin() {
    let world = World::new().await;
    let (org, _) = world.org_connection();
    let cloud = world.cloud();
    for person in [ada(), ben()] {
        cloud
            .may_use(&CallCtx::Person(person), org)
            .await
            .expect("an admin");
    }
    cloud
        .create(&CallCtx::Person(ben()), org, request())
        .await
        .expect("created through the company's account");
}

#[tokio::test]
async fn usable_lists_org_connections_and_only_the_callers_own() {
    let world = World::new().await;
    let (org, _) = world.org_connection();
    let (ada_own, _) = world.add_connection(
        ScopeKind::User,
        Some(ada()),
        Status::Active,
        "Ada's account",
    );
    let (ben_own, _) = world.add_connection(
        ScopeKind::User,
        Some(ben()),
        Status::Active,
        "Ben's account",
    );
    let cloud = world.cloud();

    let ada_sees = cloud
        .usable(&CallCtx::Person(ada()), "digitalocean")
        .await
        .unwrap();
    let ids: Vec<ConnectionId> = ada_sees.iter().map(|c| c.id).collect();
    assert!(ids.contains(&org) && ids.contains(&ada_own));
    assert!(
        !ids.contains(&ben_own),
        "another admin's own account is never listed"
    );
    let own = ada_sees.iter().find(|c| c.id == ada_own).unwrap();
    assert_eq!(own.scope, ScopeKind::User);
    assert_eq!(own.label, "Ada's account");
    assert_eq!(own.state, Status::Active);
    assert_eq!(own.owner, Some(ada()));
    let company = ada_sees.iter().find(|c| c.id == org).unwrap();
    assert_eq!(company.scope, ScopeKind::Org);
    assert_eq!(company.label, "Example Team (ops@example.com)");
    assert_eq!(company.owner, None);

    let ben_sees = cloud
        .usable(&CallCtx::Person(ben()), "digitalocean")
        .await
        .unwrap();
    let ids: Vec<ConnectionId> = ben_sees.iter().map(|c| c.id).collect();
    assert!(ids.contains(&org) && ids.contains(&ben_own) && !ids.contains(&ada_own));

    // The system actor picks nothing; it only uses what it is handed.
    assert!(
        cloud
            .usable(&CallCtx::System { connection: org }, "digitalocean")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        cloud
            .usable(&CallCtx::Person(ada()), "hetzner")
            .await
            .unwrap_err(),
        CloudError::Unconfigured
    );
}

#[tokio::test]
async fn a_connection_that_is_not_active_or_not_there_is_refused() {
    let world = World::new().await;
    let (stale, _) = world.add_connection(ScopeKind::Org, None, Status::NeedsReauth, "Old");
    let (revoked, _) = world.add_connection(ScopeKind::Org, None, Status::Revoked, "Gone");
    let cloud = world.cloud();
    let cx = CallCtx::Person(ada());
    assert_eq!(
        cloud.may_use(&cx, stale).await,
        Err(CloudError::NeedsReauth)
    );
    assert_eq!(
        cloud.choices(&cx, stale).await.unwrap_err(),
        CloudError::NeedsReauth
    );
    assert_eq!(
        cloud.may_use(&cx, revoked).await,
        Err(CloudError::ConnectionMissing)
    );
    assert_eq!(
        cloud.may_use(&cx, ConnectionId::new()).await,
        Err(CloudError::ConnectionMissing)
    );
    assert!(
        world
            .fake
            .requests()
            .iter()
            .all(|r| !r.path.starts_with("/v2/")),
        "no call reached the provider"
    );
}

#[tokio::test]
async fn may_use_does_not_call_the_provider() {
    let world = World::new().await;
    let (org, _) = world.org_connection();
    world
        .cloud()
        .may_use(&CallCtx::Person(ada()), org)
        .await
        .unwrap();
    assert!(world.fake.requests().is_empty());
}

#[tokio::test]
async fn without_a_client_every_method_is_unconfigured() {
    let none = NoCloudServers;
    assert!(none.providers().is_empty());
    let cx = CallCtx::Person(ada());
    let conn = ConnectionId::new();
    assert_eq!(
        none.usable(&cx, "digitalocean").await.unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(none.may_use(&cx, conn).await, Err(CloudError::Unconfigured));
    assert_eq!(
        none.choices(&cx, conn).await.unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(
        none.create(&cx, conn, request()).await.unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(
        none.find_by_tag(&cx, conn, "t").await.unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(
        none.get(&cx, conn, "1").await.unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(
        none.destroy(&cx, conn, "1").await.unwrap_err(),
        CloudError::Unconfigured
    );
}

// ---- the firewall (plan D6, T5)

const NAME: &str = "wrapt-server-0190aaaa-0000-7000-8000-00000000f001";

fn api_calls(world: &World) -> Vec<(String, String)> {
    world
        .fake
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/v2/"))
        .map(|r| (r.method, r.path))
        .collect()
}

#[tokio::test]
async fn ensure_firewall_creates_one_with_only_the_one_port_open_inbound() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cloud = world.cloud();
    let id = cloud
        .ensure_firewall(&CallCtx::Person(ada()), conn, NAME, "400101", 2222)
        .await
        .unwrap();
    let live = world.fake.firewalls();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, id);
    assert_eq!(live[0].name, NAME);
    let all = json!(["0.0.0.0/0", "::/0"]);
    assert_eq!(
        world.fake.firewall_bodies(),
        vec![json!({
            "name": NAME,
            "droplet_ids": [400_101],
            "inbound_rules": [
                {"protocol": "tcp", "ports": "2222", "sources": {"addresses": all}}
            ],
            "outbound_rules": [
                {"protocol": "tcp", "ports": "all", "destinations": {"addresses": all}},
                {"protocol": "udp", "ports": "all", "destinations": {"addresses": all}},
                {"protocol": "icmp", "destinations": {"addresses": all}},
            ],
        })]
    );
}

#[tokio::test]
async fn ensure_firewall_finds_an_existing_one_by_name_even_on_a_later_page() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world.fake.set_firewall_page_size(2);
    for n in 0..4 {
        world.fake.seed_firewall(&format!("other-{n}"));
    }
    let wanted = world.fake.seed_firewall(NAME);
    world.fake.seed_firewall("after");
    let id = world
        .cloud()
        .ensure_firewall(&CallCtx::Person(ada()), conn, NAME, "400101", 2222)
        .await
        .unwrap();
    assert_eq!(id, wanted);
    assert!(world.fake.firewall_bodies().is_empty(), "nothing created");
    assert_eq!(world.fake.firewalls().len(), 6);
    let lists = api_calls(&world)
        .iter()
        .filter(|(m, p)| m == "GET" && p == "/v2/firewalls")
        .count();
    assert_eq!(lists, 3, "followed the pages up to the one with the name");
}

#[tokio::test]
async fn ensure_firewall_twice_creates_one() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cloud = world.cloud();
    let cx = CallCtx::Person(ada());
    let first = cloud
        .ensure_firewall(&cx, conn, NAME, "400101", 2222)
        .await
        .unwrap();
    let second = cloud
        .ensure_firewall(&cx, conn, NAME, "400101", 2222)
        .await
        .unwrap();
    assert_eq!(first, second);
    assert_eq!(world.fake.firewall_bodies().len(), 1);
}

#[tokio::test]
async fn ensure_firewall_refuses_a_droplet_that_is_not_a_number_without_a_request() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let error = world
        .cloud()
        .ensure_firewall(&CallCtx::Person(ada()), conn, NAME, "not-a-number", 2222)
        .await
        .unwrap_err();
    assert!(matches!(error, CloudError::Refused { .. }), "{error:?}");
    assert!(api_calls(&world).is_empty());
}

#[tokio::test]
async fn remove_firewall_deletes_every_firewall_of_that_name() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world.fake.set_firewall_page_size(2);
    world.fake.seed_firewall(NAME);
    world.fake.seed_firewall("keep-me");
    world.fake.seed_firewall(NAME);
    world.fake.seed_firewall("keep-me-too");
    world.fake.seed_firewall(NAME);
    let cloud = world.cloud();
    let cx = CallCtx::Person(ada());
    cloud.remove_firewall(&cx, conn, NAME).await.unwrap();
    let left: Vec<String> = world.fake.firewalls().into_iter().map(|f| f.name).collect();
    assert_eq!(left, vec!["keep-me", "keep-me-too"]);
    // None is done too.
    cloud.remove_firewall(&cx, conn, NAME).await.unwrap();
    cloud.remove_firewall(&cx, conn, "never-was").await.unwrap();
    assert_eq!(world.fake.firewalls().len(), 2);
}

#[tokio::test]
async fn another_persons_connection_is_not_yours_before_any_firewall_request() {
    let world = World::new().await;
    let (mine, _) = world.add_connection(ScopeKind::User, Some(ada()), Status::Active, "Ada");
    let other = CallCtx::Person(ben());
    let cloud = world.cloud();
    assert_eq!(
        cloud
            .ensure_firewall(&other, mine, NAME, "400101", 2222)
            .await
            .unwrap_err(),
        CloudError::NotYours
    );
    assert_eq!(
        cloud.remove_firewall(&other, mine, NAME).await.unwrap_err(),
        CloudError::NotYours
    );
    assert!(api_calls(&world).is_empty());
}

#[tokio::test]
async fn the_system_actor_uses_firewalls_only_with_the_connection_it_is_given() {
    let world = World::new().await;
    let (named, _) = world.add_connection(ScopeKind::User, Some(ada()), Status::Active, "Ada");
    let (org, _) = world.org_connection();
    let cloud = world.cloud();
    let system = CallCtx::System { connection: named };
    cloud
        .ensure_firewall(&system, named, NAME, "400101", 2222)
        .await
        .unwrap();
    cloud.remove_firewall(&system, named, NAME).await.unwrap();
    assert!(world.fake.firewalls().is_empty());
    let before = api_calls(&world).len();
    assert_eq!(
        cloud
            .ensure_firewall(&system, org, NAME, "400101", 2222)
            .await
            .unwrap_err(),
        CloudError::NotYours
    );
    assert_eq!(
        cloud.remove_firewall(&system, org, NAME).await.unwrap_err(),
        CloudError::NotYours
    );
    assert_eq!(api_calls(&world).len(), before);
}

#[tokio::test]
async fn a_401_on_a_firewall_call_refreshes_once_and_retries() {
    let world = World::new().await;
    let (conn, tokens) = world.org_connection();
    *tokens.after_reject.lock().unwrap() = Some(world.fake.issue_access_token());
    world.fake.fail_next(1, 401);
    world
        .cloud()
        .ensure_firewall(&CallCtx::Person(ada()), conn, NAME, "400101", 2222)
        .await
        .expect("retried with the new token");
    assert_eq!(tokens.rejected().len(), 1);
    assert_eq!(world.fake.firewall_bodies().len(), 1);
}

#[tokio::test]
async fn firewall_failures_map_like_the_droplet_ones() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cloud = world.cloud();
    let cx = CallCtx::Person(ada());
    world.fake.fail_next(1, 422);
    assert_eq!(
        cloud
            .ensure_firewall(&cx, conn, NAME, "400101", 2222)
            .await
            .unwrap_err(),
        CloudError::Refused {
            message: world.fake.refusal_message().to_owned()
        }
    );
    world.fake.fail_next(1, 429);
    assert_eq!(
        cloud
            .ensure_firewall(&cx, conn, NAME, "400101", 2222)
            .await
            .unwrap_err(),
        CloudError::RateLimited
    );
    world.fake.fail_next(1, 503);
    assert_eq!(
        cloud.remove_firewall(&cx, conn, NAME).await.unwrap_err(),
        CloudError::Unreachable
    );
    world.fake.fail_next(1, 429);
    assert_eq!(
        cloud.remove_firewall(&cx, conn, NAME).await.unwrap_err(),
        CloudError::RateLimited
    );
}

#[tokio::test]
async fn without_a_client_the_firewall_calls_are_unconfigured_or_done() {
    let none = NoCloudServers;
    let cx = CallCtx::Person(ada());
    let conn = ConnectionId::new();
    assert_eq!(
        none.ensure_firewall(&cx, conn, NAME, "1", 2222)
            .await
            .unwrap_err(),
        CloudError::Unconfigured
    );
    assert_eq!(none.remove_firewall(&cx, conn, NAME).await, Ok(()));
}

#[tokio::test]
async fn open_and_close_firewall_port_add_and_take_back_one_rule_and_change_nothing_else() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cloud = world.cloud();
    let cx = CallCtx::System { connection: conn };
    cloud
        .ensure_firewall(&cx, conn, NAME, "400101", 2222)
        .await
        .unwrap();
    assert!(
        cloud
            .open_firewall_port(&cx, conn, NAME, 443)
            .await
            .unwrap()
    );
    assert_eq!(world.fake.firewalls()[0].inbound_ports, ["2222", "443"]);
    // Open already: nothing is sent and nothing is to be taken back later.
    let before = world.fake.firewall_rule_bodies().len();
    assert!(
        !cloud
            .open_firewall_port(&cx, conn, NAME, 443)
            .await
            .unwrap()
    );
    assert_eq!(world.fake.firewall_rule_bodies().len(), before);
    let all = json!(["0.0.0.0/0", "::/0"]);
    assert_eq!(
        world.fake.firewall_rule_bodies(),
        vec![(
            "POST".to_owned(),
            json!({"inbound_rules": [
                {"protocol": "tcp", "ports": "443", "sources": {"addresses": all}}
            ]})
        )]
    );
    cloud
        .close_firewall_port(&cx, conn, NAME, 443)
        .await
        .unwrap();
    assert_eq!(world.fake.firewalls()[0].inbound_ports, ["2222"]);
    // Not open, or no such firewall: done.
    cloud
        .close_firewall_port(&cx, conn, NAME, 443)
        .await
        .unwrap();
    cloud
        .close_firewall_port(&cx, conn, "never-was", 443)
        .await
        .unwrap();
    assert!(matches!(
        cloud
            .open_firewall_port(&cx, conn, "never-was", 443)
            .await
            .unwrap_err(),
        CloudError::Refused { .. }
    ));
}
