//! The API client behind `CloudServers`, against the fake DigitalOcean: choices, create, find,
//! get, destroy and the error mapping (plan D2, B1).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io;
use std::sync::{Arc, Mutex};

use support::{World, ada};
use wrapt_integrations_api::domain::{CallCtx, CloudError, CloudServerStatus, CreateServer};

const USER_DATA: &str =
    "#cloud-config\nwrite_files:\n- path: /run/pair\n  content: pairing-token-abc123-secret\n";

fn request(name: &str) -> CreateServer {
    CreateServer::new(
        name,
        "fra1",
        "s-2vcpu-4gb",
        USER_DATA,
        vec!["wrapt-runner".to_owned(), "wrapt-server-7".to_owned()],
    )
}

fn api_requests(world: &World) -> Vec<String> {
    world
        .fake
        .requests()
        .into_iter()
        .filter(|r| r.path.starts_with("/v2/"))
        .map(|r| format!("{} {}", r.method, r.path))
        .collect()
}

#[tokio::test]
async fn choices_list_regions_and_the_sizes_that_can_run_a_runner() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let choices = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .expect("choices");
    let regions: Vec<&str> = choices.regions.iter().map(|r| r.slug.as_str()).collect();
    assert_eq!(
        regions,
        vec!["fra1", "nyc1"],
        "unavailable regions are left out"
    );
    let sizes: Vec<&str> = choices.sizes.iter().map(|s| s.slug.as_str()).collect();
    assert_eq!(
        sizes,
        vec!["s-2vcpu-4gb", "s-4vcpu-8gb"],
        "at least 2 vCPUs and 4 GB, and available"
    );
    let small = &choices.sizes[0];
    assert_eq!(small.vcpus, 2);
    assert_eq!(small.memory_mb, 4096);
    assert_eq!(small.disk_gb, 80);
    assert!((small.price_hourly - 0.03571).abs() < 1e-9);
    assert!((small.price_monthly - 24.0).abs() < 1e-9);
    assert_eq!(small.regions, vec!["fra1", "nyc1"]);
}

#[tokio::test]
async fn create_posts_name_region_size_image_tags_and_user_data() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let made = world
        .cloud()
        .create(&CallCtx::Person(ada()), conn, request("runner-one"))
        .await
        .expect("created");
    assert_eq!(made.status, CloudServerStatus::Creating);
    assert_eq!(made.public_ipv4, None);
    let created = world.fake.created();
    assert_eq!(created.len(), 1);
    let c = &created[0];
    assert_eq!(c.id, made.provider_ref);
    assert_eq!(c.name, "runner-one");
    assert_eq!(c.region, "fra1");
    assert_eq!(c.size, "s-2vcpu-4gb");
    assert_eq!(c.image, "ubuntu-24-04-x64");
    assert_eq!(c.tags, vec!["wrapt-runner", "wrapt-server-7"]);
    assert_eq!(c.user_data, USER_DATA);
    assert!(
        world
            .gate
            .keys()
            .iter()
            .any(|(key, _)| key == "digitalocean:api")
    );
}

#[tokio::test]
async fn find_by_tag_finds_a_droplet_created_by_a_lost_call() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    // The create succeeded at DigitalOcean; the answer was lost.
    world.fake.lose_next_create_answer();
    let lost = world
        .cloud()
        .create(&CallCtx::Person(ada()), conn, request("runner-lost"))
        .await
        .unwrap_err();
    assert_eq!(lost, CloudError::Unreachable);
    let found = world
        .cloud()
        .find_by_tag(&CallCtx::Person(ada()), conn, "wrapt-server-7")
        .await
        .expect("found")
        .expect("one droplet");
    assert_eq!(found.provider_ref, world.fake.created()[0].id);
    let none = world
        .cloud()
        .find_by_tag(&CallCtx::Person(ada()), conn, "wrapt-server-404")
        .await
        .expect("answered");
    assert_eq!(none, None);
}

#[tokio::test]
async fn get_maps_new_active_off_and_a_missing_droplet_is_gone() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cx = CallCtx::Person(ada());
    world.fake.keep_new(true);
    let made = world
        .cloud()
        .create(&cx, conn, request("runner-one"))
        .await
        .unwrap();
    let id = made.provider_ref.clone();

    let seen = world.cloud().get(&cx, conn, &id).await.unwrap().unwrap();
    assert_eq!(
        seen.status,
        CloudServerStatus::Creating,
        "a droplet that stays new"
    );
    assert_eq!(seen.public_ipv4, None);

    world.fake.keep_new(false);
    let seen = world.cloud().get(&cx, conn, &id).await.unwrap().unwrap();
    assert_eq!(seen.status, CloudServerStatus::Active);
    assert_eq!(
        seen.public_ipv4.as_deref(),
        Some("203.0.113.10"),
        "the public address, not the private one"
    );

    world.fake.set_droplet_status(&id, "off");
    let seen = world.cloud().get(&cx, conn, &id).await.unwrap().unwrap();
    assert_eq!(seen.status, CloudServerStatus::Off);

    world.fake.delete_outside_wrapt(&id);
    assert_eq!(world.cloud().get(&cx, conn, &id).await.unwrap(), None);
}

#[tokio::test]
async fn destroy_deletes_and_a_missing_droplet_counts_as_done() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    let cx = CallCtx::Person(ada());
    let made = world
        .cloud()
        .create(&cx, conn, request("runner-one"))
        .await
        .unwrap();
    world
        .cloud()
        .destroy(&cx, conn, &made.provider_ref)
        .await
        .expect("destroyed");
    assert!(world.fake.droplets().is_empty());
    // Again: the droplet is gone, which is the goal.
    world
        .cloud()
        .destroy(&cx, conn, &made.provider_ref)
        .await
        .expect("a 404 is done");
    world
        .cloud()
        .destroy(&cx, conn, "999999")
        .await
        .expect("never existed");
}

#[tokio::test]
async fn a_401_then_a_successful_refresh_retries_once_and_succeeds() {
    let world = World::new().await;
    let (conn, tokens) = world.org_connection();
    *tokens.after_reject.lock().unwrap() = Some(world.fake.issue_access_token());
    world.fake.fail_next(1, 401);
    let choices = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .expect("retried with the new token");
    assert!(!choices.sizes.is_empty());
    assert_eq!(tokens.rejected().len(), 1);
    let calls = api_requests(&world);
    let first = &calls[0];
    assert!(
        calls.iter().filter(|c| *c == first).count() >= 2,
        "the first call was made twice: {calls:?}"
    );
}

#[tokio::test]
async fn a_second_401_after_the_refresh_is_needs_reauth() {
    let world = World::new().await;
    let (conn, tokens) = world.org_connection();
    *tokens.after_reject.lock().unwrap() = Some(world.fake.issue_access_token());
    world.fake.fail_next(5, 401);
    let error = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .unwrap_err();
    assert_eq!(error, CloudError::NeedsReauth);
    assert_eq!(
        tokens.rejected().len(),
        2,
        "each rejected token is reported"
    );
    let calls = api_requests(&world);
    assert_eq!(
        calls.len(),
        2,
        "tried once more, not a third time: {calls:?}"
    );
}

#[tokio::test]
async fn a_401_with_a_refresh_that_fails_is_needs_reauth() {
    let world = World::new().await;
    let (conn, tokens) = world.org_connection();
    *tokens.reject_error.lock().unwrap() = Some(
        wrapt_integrations_api::sdk::ConnectorError::InvalidGrant("gone".to_owned()),
    );
    world.fake.fail_next(1, 401);
    let error = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .unwrap_err();
    assert_eq!(error, CloudError::NeedsReauth);
    assert_eq!(
        api_requests(&world).len(),
        1,
        "no retry after a failed refresh"
    );
}

#[tokio::test]
async fn a_422_is_refused_with_digitaloceans_message() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world.fake.fail_next(1, 422);
    let error = world
        .cloud()
        .create(&CallCtx::Person(ada()), conn, request("runner-one"))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        CloudError::Refused {
            message: world.fake.refusal_message().to_owned()
        }
    );
}

#[tokio::test]
async fn a_429_is_rate_limited() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world.fake.fail_next(1, 429);
    let error = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .unwrap_err();
    assert_eq!(error, CloudError::RateLimited);
}

#[tokio::test]
async fn a_5xx_is_unreachable() {
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world.fake.fail_next(1, 503);
    let error = world
        .cloud()
        .choices(&CallCtx::Person(ada()), conn)
        .await
        .unwrap_err();
    assert_eq!(error, CloudError::Unreachable);
}

#[tokio::test]
async fn a_closed_port_is_unreachable() {
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let world = World::with_settings(|s| {
        s.api_base_url = format!("http://127.0.0.1:{closed}/v2").parse().unwrap();
    })
    .await;
    let (conn, _) = world.org_connection();
    let error = world
        .cloud()
        .destroy(&CallCtx::Person(ada()), conn, "1")
        .await
        .unwrap_err();
    assert_eq!(error, CloudError::Unreachable);
}

#[tokio::test]
async fn a_slow_create_still_answers() {
    // The fake's slow switch holds the answer for a moment; the client's own timeout is far
    // longer, so the answer arrives (no spurious failure).
    let world = World::new().await;
    let (conn, _) = world.org_connection();
    world
        .fake
        .slow_create(std::time::Duration::from_millis(300));
    let made = world
        .cloud()
        .create(&CallCtx::Person(ada()), conn, request("runner-slow"))
        .await
        .expect("a slow create still answers");
    assert_eq!(made.status, CloudServerStatus::Creating);
}

/// A `MakeWriter` that keeps everything written.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
    type Writer = Sink;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn the_user_data_never_appears_in_debug_or_in_a_log_line() {
    let sink = Sink::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(sink.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let req = request("runner-one");
    let debug = format!("{req:?}");
    assert!(!debug.contains("pairing-token-abc123-secret"), "{debug}");
    assert!(!debug.contains("cloud-config"), "{debug}");
    assert!(debug.contains("runner-one"), "other fields stay visible");

    let world = World::new().await;
    let (conn, _) = world.org_connection();
    // A success, a refusal, a rate limit and an outage: every path logs at most what it needs.
    world
        .cloud()
        .create(&CallCtx::Person(ada()), conn, req.clone())
        .await
        .unwrap();
    for status in [422, 429, 503, 401] {
        world.fake.fail_next(1, status);
        let _ = world
            .cloud()
            .create(&CallCtx::Person(ada()), conn, req.clone())
            .await;
    }
    let logged = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert!(
        !logged.contains("pairing-token-abc123-secret"),
        "the log holds the user data: {logged}"
    );
    assert!(!logged.contains("cloud-config"), "{logged}");
}
