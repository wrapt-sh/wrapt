//! D8, D12: registration, subjects and ACLs of the service's events.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use support::World;
use wrapt_events::AclSnapshot;
use wrapt_integrations::{derive_uuid, emit_item, external_ref, item_subject, module_events};
use wrapt_integrations_api::events::{
    GithubBranchSyncedV1, GithubPullRequestSyncedV1, GithubRepository, Origin, PullRequestState,
};
use wrapt_integrations_api::sdk::NormalizedItem;

fn repo() -> GithubRepository {
    GithubRepository {
        id: 4242,
        full_name: "acme/web".to_owned(),
        default_branch: "main".to_owned(),
        private: true,
    }
}

fn pull_request() -> GithubPullRequestSyncedV1 {
    GithubPullRequestSyncedV1 {
        connection_id: uuid::Uuid::nil(),
        installation_id: 7001,
        repository: repo(),
        number: 12,
        url: "https://github.example/acme/web/pull/12".to_owned(),
        title: "Add the thing".to_owned(),
        body: String::new(),
        body_truncated: false,
        state: PullRequestState::Open,
        draft: false,
        merged: false,
        merged_at: None,
        closed_at: None,
        head_ref: "feature/thing".to_owned(),
        head_sha: "abc123".to_owned(),
        head_repo: None,
        base_ref: "main".to_owned(),
        author_login: "maya".to_owned(),
        updated_at: "2026-10-26T12:00:00Z".parse().unwrap(),
        action: Some("opened".to_owned()),
        origin: Origin::Webhook,
        delivery_id: Some("d-1".to_owned()),
        sender_login: Some("maya".to_owned()),
    }
}

#[test]
fn every_integrations_event_is_registered() {
    let events = wrapt_events::Events::builder()
        .module(module_events())
        .build()
        .unwrap();
    let types: Vec<String> = events
        .catalog()
        .into_iter()
        .map(|e| e.event_type.to_string())
        .collect();
    for want in [
        "integrations.connection.connected",
        "integrations.connection.reauth_required",
        "integrations.connection.revoked",
        "integrations.connection.status_changed",
        "integrations.provider.degraded",
        "integrations.github_pull_request.synced",
        "integrations.github_branch.synced",
        "integrations.google_calendar_event.synced",
        "integrations.google_calendar.resynced",
    ] {
        assert!(
            types.iter().any(|t| t == want),
            "{want} is not registered: {types:?}"
        );
    }
}

#[test]
fn item_subjects_are_valid_external_refs_with_stable_ids() {
    let item = NormalizedItem::github_pull_request(pull_request());
    let subject = item_subject(&item).unwrap();
    assert_eq!(subject.reference.to_string(), "github:4242:pr:12");
    assert_eq!(subject.id, derive_uuid("github:4242:pr:12"));
    assert_eq!(subject.id.get_version_num(), 8);
    assert_eq!(subject.version.unwrap().get(), item.version);
    assert_eq!(item_subject(&item).unwrap(), subject, "stable across calls");

    // A branch name with a slash keeps a valid reference; the id still comes from the real key.
    let branch = NormalizedItem::github_branch(
        GithubBranchSyncedV1 {
            connection_id: uuid::Uuid::nil(),
            installation_id: 7001,
            repository: repo(),
            branch: "feature/thing v2".to_owned(),
            exists: true,
            head_sha: Some("abc".to_owned()),
            action: None,
            origin: Origin::Backfill,
            delivery_id: None,
            sender_login: None,
        },
        1_000,
    );
    let subject = item_subject(&branch).unwrap();
    let text = subject.reference.to_string();
    assert!(text.starts_with("github:4242:branch:feature"), "{text}");
    assert!(text.parse::<wrapt_core::refs::Ref>().is_ok(), "{text}");
    assert_eq!(
        subject.id,
        derive_uuid("github:4242:branch:feature/thing v2")
    );
    // a very long id is cut and still valid
    let long = external_ref("github", &"x".repeat(500))
        .unwrap()
        .to_string();
    assert!(long.len() <= 210 && long.parse::<wrapt_core::refs::Ref>().is_ok());
    assert!(external_ref("1bad", "x").is_err());
}

#[tokio::test]
async fn emit_item_writes_the_synced_event_in_the_callers_transaction() {
    let w = World::new().await;
    let mut tx = w.tx().await;
    let item = NormalizedItem::github_pull_request(pull_request());
    emit_item(w.svc.events(), &mut tx, &item, AclSnapshot::org())
        .await
        .unwrap();
    wrapt_testkit::assert_emitted!(
        tx,
        "integrations.github_pull_request.synced",
        subject = "github:4242:pr:12"
    );
    tx.commit().await.unwrap();
    let rows = w.emitted("integrations.github_pull_request.synced").await;
    assert_eq!(rows[0].1["number"], 12);
    assert_eq!(rows[0].2["visibility"], "org");
}

#[tokio::test]
async fn google_items_emit_with_the_owners_restricted_visibility() {
    use wrapt_integrations_api::events::{GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1};
    let w = World::new().await;
    let owner = support::TOM.as_uuid();
    let event: GoogleCalendarEventSyncedV1 = serde_json::from_value(serde_json::json!({
        "connection_id": uuid::Uuid::nil(),
        "owner_user_id": owner,
        "calendar_id": "primary",
        "event": {"id": "ev1", "status": "confirmed", "visibility": "default"}
    }))
    .unwrap();
    let resynced: GoogleCalendarResyncedV1 = serde_json::from_value(serde_json::json!({
        "connection_id": uuid::Uuid::nil(),
        "owner_user_id": owner,
        "calendar_id": "primary",
        "listing_id": uuid::Uuid::nil(),
        "started_at": "2026-10-27T10:00:00Z",
        "window_start": "2026-06-29T10:00:00Z",
        "item_count": 3
    }))
    .unwrap();
    let acl = AclSnapshot::restricted(vec![owner]);
    let mut tx = w.tx().await;
    for item in [
        NormalizedItem::google_calendar_event(event, "sub-1", 5),
        NormalizedItem::google_calendar_resynced(resynced, "sub-1"),
    ] {
        emit_item(w.svc.events(), &mut tx, &item, acl.clone())
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    for event_type in [
        "integrations.google_calendar_event.synced",
        "integrations.google_calendar.resynced",
    ] {
        let rows = w.emitted(event_type).await;
        assert_eq!(rows.len(), 1, "{event_type}");
        assert_eq!(rows[0].2["visibility"], "restricted", "{event_type}");
        assert_eq!(
            rows[0].2["principals"],
            serde_json::json!([owner.to_string()])
        );
    }
}
