//! Signed webhook delivery to a service plugin (PL8 T5, D4, amendments A5 and A7, ADR-0006): the
//! signature and ids, retries over 24 hours on a manual clock, dead letters and `retry`, the
//! auto-disable with its Inbox event, what is and is not delivered, a change of ACL or of the
//! plugin's reach between queueing and a retry, and disable, remove, purge and rotation stopping
//! deliveries. Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use sqlx::Row;
use support::service::{GADGET_PRIVATE, GADGET_UPDATED, ID, Sw, perms};
use uuid::Uuid;
use wrapt_plugins::retry_delay_secs;
use wrapt_plugins_api::{PluginServiceTier, PluginState, PluginsError, PluginsService};

async fn sw() -> Sw {
    Sw::start(perms(&[GADGET_UPDATED], &[])).await
}

async fn scalar(s: &Sw, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(s.w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_delivery_is_signed_carries_the_ids_and_is_not_part_of_the_events_transaction() {
    let s = sw().await;
    let event = s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    let queued = s.deliveries(None).await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].status, "pending");
    assert_eq!(queued[0].event_id, event.as_uuid());
    assert!(s.svc.webhooks().is_empty(), "queueing sends nothing");

    assert_eq!(s.deliver().await, 1);
    let hooks = s.svc.webhooks();
    assert_eq!(hooks.len(), 1);
    let h = &hooks[0];
    assert_eq!(h.signature_valid, Some(true));
    assert_eq!(
        h.header("workplace-event-id"),
        Some(event.as_uuid().to_string().as_str())
    );
    assert_eq!(h.header("workplace-event-type"), Some(GADGET_UPDATED));
    assert_eq!(
        h.header("workplace-delivery-id"),
        Some(queued[0].id.to_string().as_str())
    );
    assert!(
        h.header("workplace-signature")
            .is_some_and(|v| v.starts_with("t=") && v.contains(",v1="))
    );
    let body = h.json();
    assert_eq!(body["type"], GADGET_UPDATED);
    assert_eq!(body["payload"]["title"], "Gadget one");
    assert_eq!(body["delivery_id"], queued[0].id.to_string());
    assert!(body.get("acl").is_none(), "the ACL snapshot stays inside");
    let d = &s.deliveries(None).await[0];
    assert_eq!(
        (d.status.as_str(), d.attempts, d.last_status),
        ("delivered", 1, Some(204))
    );

    // Draining again queues nothing twice and a delivered row is not attempted again.
    wrapt_testkit::events::replay(&s.events, &s.w.db, "plugins.webhooks")
        .await
        .unwrap();
    assert_eq!(s.deliveries(None).await.len(), 1);
    assert_eq!(s.deliver().await, 0);
}

#[tokio::test]
async fn an_event_rolled_back_is_never_delivered() {
    let s = sw().await;
    let mut tx = s.begin().await;
    s.emit_in(&mut tx, GADGET_UPDATED, None).await;
    tx.rollback().await.unwrap();
    s.drain().await;
    assert!(s.deliveries(None).await.is_empty());
    assert_eq!(s.deliver().await, 0);
    assert!(s.svc.webhooks().is_empty());
}

#[tokio::test]
async fn the_fake_plugin_rejects_a_bad_signature_and_a_4xx_is_dead_at_once() {
    let s = sw().await;
    s.svc.set_secret("whsec_not_the_one_we_signed_with");
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    let hooks = s.svc.webhooks();
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0].signature_valid, Some(false));
    let d = &s.deliveries(None).await[0];
    assert_eq!(
        (
            d.status.as_str(),
            d.attempts,
            d.last_status,
            d.next_attempt_at
        ),
        ("dead", 1, Some(401), None)
    );
    // Dead at once: nothing is retried, however long we wait.
    s.advance(3 * 3600);
    assert_eq!(s.deliver().await, 0);
    assert_eq!(s.svc.webhooks().len(), 1);
    // The dead delivery is in the audit trail, without content.
    assert!(
        s.w.audit_actions()
            .await
            .contains(&"plugins.webhook_dead".to_owned())
    );
    let details = s.w.audit_details("plugins.webhook_dead").await;
    assert_eq!(details["plugin"], ID);
    assert_eq!(details["attempts"], 1);
}

#[tokio::test]
async fn a_400_is_dead_at_once_but_408_and_429_retry() {
    let s = sw().await;
    s.svc.fail_with(Some(400));
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    let d = &s.deliveries(None).await[0];
    assert_eq!((d.status.as_str(), d.last_status), ("dead", Some(400)));

    for code in [429, 408] {
        let s = sw().await;
        s.svc.fail_with(Some(code));
        s.emit_gadget(GADGET_UPDATED, None).await;
        s.drain().await;
        s.deliver().await;
        let d = &s.deliveries(None).await[0];
        assert_eq!((d.status.as_str(), d.attempts), ("retrying", 1), "{code}");
        assert_eq!(
            d.next_attempt_at.map(wrapt_core::Timestamp::as_microsecond),
            Some(s.now().as_microsecond() + 30_000_000)
        );
        // Healed: the retry delivers with the same delivery id.
        s.svc.fail_with(None);
        s.advance(30);
        assert_eq!(s.deliver().await, 1);
        let d = &s.deliveries(None).await[0];
        assert_eq!((d.status.as_str(), d.attempts), ("delivered", 2));
        let ids: Vec<_> = s
            .svc
            .webhooks()
            .iter()
            .map(|h| h.header("workplace-delivery-id").unwrap().to_owned())
            .collect();
        assert_eq!(
            ids,
            [d.id.to_string(), d.id.to_string()],
            "stable across retries"
        );
    }
}

#[tokio::test]
async fn a_failing_service_is_retried_with_backoff_for_24_hours_then_dead_and_the_subscription_is_disabled()
 {
    let s = sw().await;
    s.svc.fail_with(Some(500));
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    // The window counts from when the delivery was queued.
    let start = s.deliveries(None).await[0].created_at.as_microsecond();
    let mut gaps = Vec::new();
    // Bounded: a wrong schedule must fail the test, not spin it.
    for _ in 0..64 {
        s.deliver().await;
        let d = s.deliveries(None).await.remove(0);
        if d.status == "dead" {
            break;
        }
        assert_eq!(d.status, "retrying");
        // The schedule has a fraction of a second (the manual clock does): measure and advance
        // in microseconds, so the delivery is due exactly when the clock reaches it.
        let next = d.next_attempt_at.unwrap();
        let attempted = s.now().as_microsecond();
        // Not due yet: nothing is sent before the backoff elapsed.
        let sent = s.svc.webhooks().len();
        assert_eq!(s.deliver().await, 0);
        assert_eq!(s.svc.webhooks().len(), sent);
        gaps.push((next.as_microsecond() - attempted) / 1_000_000);
        s.advance_to(next);
    }
    assert_eq!(
        s.deliveries(None).await.remove(0).status,
        "dead",
        "the retries ended within the bound"
    );
    // 30 s doubling to 2 h, the last attempt exactly 24 hours after queueing (ADR-0006).
    assert_eq!(&gaps[..4], [30, 60, 120, 240]);
    assert!(gaps.iter().all(|g| *g <= 7200 && *g > 0));
    for (i, g) in gaps.iter().enumerate().take(8) {
        assert_eq!(*g, retry_delay_secs(i64::try_from(i).unwrap() + 1));
    }
    assert_eq!(s.now().as_microsecond() - start, 24 * 3600 * 1_000_000);
    let d = s.deliveries(None).await.remove(0);
    assert_eq!(d.status, "dead");
    assert_eq!(usize::try_from(d.attempts).unwrap(), gaps.len() + 1);
    assert_eq!(s.svc.webhooks().len(), gaps.len() + 1);

    // 24 hours of consecutive failures switch the subscription off: the admin is told through
    // an event the shell turns into an Inbox item, and no new delivery is queued.
    let told: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'plugins.plugin.webhooks_disabled'",
    )
    .fetch_one(s.w.test.admin())
    .await
    .unwrap();
    assert_eq!(told["plugin"], ID);
    assert_eq!(told["recipients"][0], support::MAYA.as_uuid().to_string());
    assert!(
        s.w.audit_actions()
            .await
            .contains(&"plugins.webhooks_disabled".to_owned())
    );
    s.svc.fail_with(None);
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    assert_eq!(
        s.deliveries(None).await.len(),
        1,
        "no new delivery while it is off"
    );

    // An admin's retry of the dead delivery turns it back on and delivers it.
    let again =
        s.w.plugins
            .retry_delivery(&s.w.admin(), ID, d.id)
            .await
            .unwrap();
    assert_eq!((again.status.as_str(), again.attempts), ("pending", 0));
    assert_eq!(s.deliver().await, 1);
    assert_eq!(s.deliveries(Some("delivered")).await.len(), 1);
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    assert_eq!(
        s.deliveries(None).await.len(),
        2,
        "queued again once it is back on"
    );
}

#[tokio::test]
async fn the_dead_letter_list_filters_pages_and_only_dead_rows_retry() {
    let s = sw().await;
    s.svc.fail_with(Some(400));
    for _ in 0..3 {
        s.emit_gadget(GADGET_UPDATED, None).await;
    }
    s.drain().await;
    s.deliver().await;
    s.svc.fail_with(None);
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.advance(1);
    s.deliver().await;
    assert_eq!(s.deliveries(Some("dead")).await.len(), 3);
    assert_eq!(s.deliveries(Some("delivered")).await.len(), 1);
    // Paging with a cursor, newest first, no row twice.
    let admin = s.w.admin();
    let p1 =
        s.w.plugins
            .deliveries(&admin, ID, None, None, 3)
            .await
            .unwrap();
    assert_eq!(p1.items.len(), 3);
    let p2 =
        s.w.plugins
            .deliveries(&admin, ID, None, p1.next_cursor.as_deref(), 3)
            .await
            .unwrap();
    assert_eq!(p2.items.len(), 1);
    assert!(p2.next_cursor.is_none());
    assert!(p1.items.iter().all(|a| a.id != p2.items[0].id));
    let e =
        s.w.plugins
            .deliveries(&admin, ID, Some("nonsense"), None, 10)
            .await
            .unwrap_err();
    assert!(matches!(e, PluginsError::Invalid(_)));
    let e =
        s.w.plugins
            .deliveries(&admin, ID, None, Some("junk"), 10)
            .await
            .unwrap_err();
    assert!(matches!(e, PluginsError::Invalid(_)));
    // Only a dead delivery can be retried; an agent and a member may not.
    let delivered = s.deliveries(Some("delivered")).await.remove(0);
    let e =
        s.w.plugins
            .retry_delivery(&admin, ID, delivered.id)
            .await
            .unwrap_err();
    assert!(matches!(e, PluginsError::InvalidState("not_dead")), "{e:?}");
    let dead = s.deliveries(Some("dead")).await.remove(0);
    for cx in [s.w.member(), s.w.agent(), s.w.guest()] {
        assert!(matches!(
            s.w.plugins.retry_delivery(&cx, ID, dead.id).await,
            Err(PluginsError::Forbidden)
        ));
        assert!(matches!(
            s.w.plugins.deliveries(&cx, ID, None, None, 10).await,
            Err(PluginsError::Forbidden)
        ));
    }
    let e =
        s.w.plugins
            .retry_delivery(&admin, ID, Uuid::now_v7())
            .await
            .unwrap_err();
    assert!(matches!(e, PluginsError::NotFound));
    let r =
        s.w.plugins
            .retry_delivery(&admin, ID, dead.id)
            .await
            .unwrap();
    assert_eq!(r.status, "pending");
}

#[tokio::test]
async fn only_approved_public_events_are_delivered() {
    // Nothing approved: nothing queued.
    let s = Sw::start(perms(&[], &[])).await;
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    assert!(s.deliveries(None).await.is_empty());
    // A type that is approved but not public is never offered to webhooks.
    let s = Sw::start(perms(&[GADGET_PRIVATE], &[])).await;
    s.emit_gadget(GADGET_PRIVATE, None).await;
    s.drain().await;
    assert!(s.deliveries(None).await.is_empty());
    assert_eq!(s.access.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_object_the_plugin_cannot_read_is_not_delivered_and_the_reach_comes_from_the_token() {
    let project_ok = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0001);
    let project_other = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0002);
    let s = sw().await;
    // Replace the install's reach: a plugin whose token holds one project only.
    s.w.plugins.disable(&s.w.admin(), ID).await.unwrap();
    sqlx::query("UPDATE plugins.service_credential SET project_ids = $1 WHERE plugin_id = $2")
        .bind(vec![project_ok])
        .bind(ID)
        .execute(s.w.test.admin())
        .await
        .unwrap();
    let creds =
        s.w.plugins
            .enable(&s.w.admin(), ID)
            .await
            .unwrap()
            .credentials
            .unwrap();
    s.svc.set_secret(&creds.signing_secret);
    s.access.set(|grant, event| {
        event
            .acl
            .projects()
            .iter()
            .all(|p| grant.projects.contains(p))
    });
    s.emit_gadget(GADGET_UPDATED, Some(project_other)).await;
    s.emit_gadget(GADGET_UPDATED, Some(project_ok)).await;
    s.drain().await;
    s.deliver().await;
    let hooks = s.svc.webhooks();
    assert_eq!(hooks.len(), 1, "only the event in the token's project");
    assert_eq!(s.deliveries(None).await.len(), 1);
    // The grant the access check saw is exactly the approved scopes, classes and projects.
    let grant = s.access.grants.lock().unwrap().last().cloned().unwrap();
    assert_eq!(grant.scopes, ["notes:read"]);
    assert_eq!(grant.data_classes, ["internal"]);
    assert_eq!(grant.projects, [project_ok]);
    assert_eq!(grant.plugin_id, ID);
}

#[tokio::test]
async fn the_acl_is_judged_again_on_every_attempt() {
    let s = sw().await;
    s.svc.fail_with(Some(503));
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    assert_eq!(s.deliveries(Some("retrying")).await.len(), 1);
    let calls = s.access.calls.load(std::sync::atomic::Ordering::SeqCst);
    // The object stops being readable between the first attempt and the retry.
    s.access.deny_all();
    s.advance(30);
    assert_eq!(s.deliver().await, 0, "nothing is sent");
    let d = s.deliveries(None).await.remove(0);
    assert_eq!(d.status, "cancelled_unauthorized");
    assert!(s.access.calls.load(std::sync::atomic::Ordering::SeqCst) > calls);
    assert_eq!(s.svc.webhooks().len(), 1);

    // A failing ACL lookup is not "yes": the attempt fails and retries.
    let s = sw().await;
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.access
        .fail
        .store(true, std::sync::atomic::Ordering::SeqCst);
    s.deliver().await;
    assert!(s.svc.webhooks().is_empty());
    let d = s.deliveries(None).await.remove(0);
    assert_eq!(d.status, "retrying");
    assert_eq!(d.last_error.as_deref(), Some("the access check failed"));
}

#[tokio::test]
async fn a_narrowing_upgrade_between_queueing_and_the_retry_stops_the_delivery() {
    let mut s = Sw::start(perms(&[GADGET_UPDATED, "acme_other.thing.done"], &[])).await;
    s.svc.fail_with(Some(500));
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    assert_eq!(s.deliveries(Some("retrying")).await.len(), 1);
    // The plugin no longer consumes the type: what is queued is cancelled, nothing more is sent.
    let before = s.creds.token.clone();
    s.upgrade("1.1.0", perms(&["acme_other.thing.done"], &[]))
        .await;
    assert!(
        s.w.identity.token_live(&before),
        "a narrowing upgrade keeps the token"
    );
    let d = s.deliveries(None).await.remove(0);
    assert_eq!(d.status, "cancelled_unauthorized");
    s.advance(3600);
    assert_eq!(s.deliver().await, 0);
    assert_eq!(s.svc.webhooks().len(), 1);
}

#[tokio::test]
async fn disable_remove_purge_and_rotation_stop_deliveries() {
    // Disable cancels what is queued; nothing is sent, even after enabling again.
    let s = sw().await;
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.w.plugins.disable(&s.w.admin(), ID).await.unwrap();
    assert_eq!(s.statuses().await, ["cancelled"]);
    assert_eq!(s.deliver().await, 0);
    let creds =
        s.w.plugins
            .enable(&s.w.admin(), ID)
            .await
            .unwrap()
            .credentials
            .unwrap();
    s.svc.set_secret(&creds.signing_secret);
    assert_eq!(s.deliver().await, 0);
    assert!(s.svc.webhooks().is_empty());

    // Rotation cancels the queue and the new secret signs what comes next.
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    let rotated =
        s.w.plugins
            .rotate_credentials(&s.w.admin(), ID)
            .await
            .unwrap()
            .credentials
            .unwrap();
    assert!(s.statuses().await.iter().all(|st| st == "cancelled"));
    assert_eq!(s.deliver().await, 0);
    s.svc.set_secret(&rotated.signing_secret);
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    assert_eq!(s.deliver().await, 1);
    assert_eq!(s.svc.webhooks()[0].signature_valid, Some(true));

    // The generation re-check: a row queued under an older generation is never sent.
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    sqlx::query(
        "UPDATE plugins.plugin SET service_generation = service_generation + 1 WHERE id = $1",
    )
    .bind(ID)
    .execute(s.w.test.admin())
    .await
    .unwrap();
    let sent = s.svc.webhooks().len();
    assert_eq!(s.deliver().await, 0);
    assert_eq!(s.svc.webhooks().len(), sent);
    assert!(s.statuses().await.contains(&"cancelled".to_owned()));

    // Remove and purge: queued rows end, then the rows are gone, and nothing is ever sent.
    let s = sw().await;
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.w.plugins.remove(&s.w.admin(), ID).await.unwrap();
    assert_eq!(s.statuses().await, ["cancelled"]);
    assert_eq!(s.deliver().await, 0);
    let purged = s.w.plugins.purge(&s.w.admin(), ID, ID).await.unwrap();
    assert_eq!(purged.state, PluginState::Purged);
    assert_eq!(
        scalar(
            &s,
            &format!("SELECT count(*) FROM plugins.webhook_delivery WHERE plugin_id = '{ID}'")
        )
        .await,
        0
    );
    assert_eq!(s.deliver().await, 0);
    assert!(s.svc.webhooks().is_empty());
}

#[tokio::test]
async fn settled_deliveries_are_kept_30_days_then_swept_and_open_ones_never() {
    let s = sw().await;
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    assert_eq!(s.deliveries(Some("delivered")).await.len(), 1);
    // A second delivery stays open: the service fails it.
    s.svc.fail_with(Some(500));
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    s.deliver().await;
    assert_eq!(s.deliveries(Some("retrying")).await.len(), 1);
    s.advance(29 * 24 * 3600);
    assert_eq!(s.w.plugins.sweep_deliveries(&s.w.admin()).await.unwrap(), 0);
    s.advance(2 * 24 * 3600);
    assert_eq!(s.w.plugins.sweep_deliveries(&s.w.admin()).await.unwrap(), 1);
    assert!(s.deliveries(Some("delivered")).await.is_empty());
    assert_eq!(
        s.deliveries(Some("retrying")).await.len(),
        1,
        "an open delivery is never swept"
    );
    let row = sqlx::query("SELECT count(*) AS n FROM plugins.webhook_delivery")
        .fetch_one(s.w.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<i64, _>("n"), 1);
}

/// The move's admission barrier (OV4f, plan D2 step 5): an eager delivery task starts only when the
/// delivery gate admits it and holds what the gate gave it until the task ends; while the gate
/// refuses (the instance is moving) no task starts and the delivery stays queued for the sweep.
#[tokio::test]
async fn an_eager_delivery_holds_the_gate_for_its_life_and_does_not_start_when_it_refuses() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct Held(Arc<AtomicUsize>);
    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
    let refusing = Arc::new(AtomicBool::new(true));
    let held = Arc::new(AtomicUsize::new(0));
    let admitted = Arc::new(AtomicUsize::new(0));
    let gate: wrapt_plugins::DeliveryGate = {
        let (refusing, held, admitted) = (refusing.clone(), held.clone(), admitted.clone());
        Arc::new(move || {
            if refusing.load(Ordering::SeqCst) {
                return None;
            }
            held.fetch_add(1, Ordering::SeqCst);
            admitted.fetch_add(1, Ordering::SeqCst);
            Some(Box::new(Held(held.clone())) as wrapt_plugins::DeliveryHold)
        })
    };
    let s = Sw::start_with(perms(&[GADGET_UPDATED], &[]), true, Some(gate)).await;

    // Refused: the delivery is queued and no task attempted it.
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(s.deliveries(Some("pending")).await.len(), 1);
    assert!(s.svc.webhooks().is_empty(), "no eager task started");
    assert_eq!(admitted.load(Ordering::SeqCst), 0);

    // Admitted: the task delivers, and the hold is released when it ends.
    refusing.store(false, Ordering::SeqCst);
    s.emit_gadget(GADGET_UPDATED, None).await;
    s.drain().await;
    for _ in 0..100 {
        if !s.svc.webhooks().is_empty() && held.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!s.svc.webhooks().is_empty(), "the eager task delivered");
    assert_eq!(admitted.load(Ordering::SeqCst), 1);
    assert_eq!(
        held.load(Ordering::SeqCst),
        0,
        "the hold ended with the task"
    );
}
