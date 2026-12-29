//! Attaching pages to entities (plan D4, D17, NTS-FR-70): Write on the page, Read on the target,
//! viewer-access `attached` links, idempotency, the events with the conjunction ACL, and the
//! provider call `list_attached`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use uuid::Uuid;
use wrapt_events::{AclSnapshot, Visibility};
use wrapt_notes_api::{AttachNote, NotesError, SpaceRole};

use crate::support::Fx;

const EDITOR: u128 = 2;
const VIEWER: u128 = 3;
const OUTSIDER: u128 = 4;

fn target(key: &str) -> AttachNote {
    AttachNote {
        target: key.to_owned(),
    }
}

async fn link_count(fx: &Fx, from: Uuid, to: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM graph.link WHERE from_id = $1 AND to_id = $2 AND kind = 'attached'",
    )
    .bind(from)
    .bind(to)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn attach_and_detach_are_idempotent_and_show_in_the_page() {
    let fx = Fx::new().await;
    let space = fx.workspace("Product").await;
    let page = fx.note(EDITOR, &space, "Page").await;
    let thing = fx.note(EDITOR, &space, "Thing").await;
    let cx = fx.cx_of(EDITOR).await;

    let attached = fx
        .service
        .attach(&cx, &page.key, target(&thing.key))
        .await
        .unwrap();
    assert_eq!(attached.attached.len(), 1);
    assert_eq!(attached.attached[0].reference, thing.key);
    assert_eq!(attached.attached[0].title.as_deref(), Some("Thing"));
    assert_eq!(attached.version, page.version.next().unwrap());
    assert_eq!(
        link_count(&fx, page.id.as_uuid(), thing.id.as_uuid()).await,
        1
    );

    // Again: nothing changes, nothing is emitted.
    let again = fx
        .service
        .attach(&cx, &page.key, target(&thing.key))
        .await
        .unwrap();
    assert_eq!(again.version, attached.version);
    assert_eq!(fx.events_of("notes.note.attached").await.len(), 1);

    let detached = fx
        .service
        .detach(&cx, &page.key, target(&thing.key))
        .await
        .unwrap();
    assert!(detached.attached.is_empty());
    assert_eq!(detached.version, attached.version.next().unwrap());
    assert_eq!(
        link_count(&fx, page.id.as_uuid(), thing.id.as_uuid()).await,
        0
    );
    let again = fx
        .service
        .detach(&cx, &page.key, target(&thing.key))
        .await
        .unwrap();
    assert_eq!(again.version, detached.version);
    assert_eq!(fx.events_of("notes.note.detached").await.len(), 1);
}

#[tokio::test]
async fn attach_needs_write_on_the_page_and_read_on_the_target() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    fx.member(&team, EDITOR, VIEWER, SpaceRole::Viewer).await;
    let page = fx.note(EDITOR, &team, "Page").await;
    let secret = fx.note(EDITOR, &team, "Secret").await;
    let public = fx.note(EDITOR, &open, "Public").await;
    let cx = fx.cx_of(EDITOR).await;

    // A viewer cannot attach.
    assert_eq!(
        fx.service
            .attach(&fx.cx_of(VIEWER).await, &page.key, target(&public.key))
            .await
            .unwrap_err(),
        NotesError::Forbidden
    );
    // An outsider cannot even see the page.
    assert_eq!(
        fx.service
            .attach(&fx.cx_of(OUTSIDER).await, &page.key, target(&public.key))
            .await
            .unwrap_err(),
        NotesError::NotFound
    );
    // An editor of a page in the open space cannot attach it to a page they cannot read: the
    // refusal is the same as for an unknown target.
    let own = fx.note(OUTSIDER, &open, "Own page").await;
    let hidden = fx
        .service
        .attach(&fx.cx_of(OUTSIDER).await, &own.key, target(&secret.key))
        .await
        .unwrap_err();
    let unknown = fx
        .service
        .attach(&fx.cx_of(OUTSIDER).await, &own.key, target("N-99999"))
        .await
        .unwrap_err();
    assert_eq!(hidden, unknown);
    assert!(matches!(hidden, NotesError::Invalid(_)));
    let nonsense = fx
        .service
        .attach(&fx.cx_of(OUTSIDER).await, &own.key, target("???"))
        .await
        .unwrap_err();
    assert_eq!(hidden, nonsense);
    // The same for detach.
    let detach = fx
        .service
        .detach(&fx.cx_of(OUTSIDER).await, &own.key, target(&secret.key))
        .await
        .unwrap_err();
    assert_eq!(hidden, detach);
    // Attaching a page to itself is refused.
    let to_self = fx
        .service
        .attach(&cx, &page.key, target(&page.key))
        .await
        .unwrap_err();
    assert!(matches!(to_self, NotesError::Invalid(_)), "{to_self:?}");
    fx.service
        .attach(&cx, &page.key, target(&public.key))
        .await
        .unwrap();
}

#[tokio::test]
async fn attached_events_carry_the_conjunction_of_the_page_and_target_acls() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let page = fx.note(EDITOR, &open, "Page").await;
    let secret = fx.note(EDITOR, &team, "Secret").await;
    let plain = fx.note(EDITOR, &open, "Plain").await;
    let cx = fx.cx_of(EDITOR).await;

    fx.service
        .attach(&cx, &page.key, target(&plain.key))
        .await
        .unwrap();
    fx.service
        .attach(&cx, &page.key, target(&secret.key))
        .await
        .unwrap();
    let events = fx.events_of("notes.note.attached").await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["acl"]["visibility"], "org");
    assert_eq!(events[0]["payload"]["target"], plain.key);
    assert_eq!(events[0]["payload"]["target_id"], json!(plain.id.as_uuid()));
    assert_eq!(events[0]["subject_ref"], page.key);
    let expected = AclSnapshot::conjunction(
        &AclSnapshot::org(),
        &AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: Visibility::Restricted,
            principals: vec![team.id.as_uuid()],
            data_class: None,
        },
    );
    assert_eq!(events[1]["acl"]["visibility"], "restricted");
    assert_eq!(events[1]["acl"]["principals"], json!(expected.principals));
    assert_eq!(events[1]["payload"]["target"], secret.key);

    fx.service
        .detach(&cx, &page.key, target(&secret.key))
        .await
        .unwrap();
    let detached = fx.events_of("notes.note.detached").await;
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0]["acl"]["visibility"], "restricted");
}

#[tokio::test]
async fn list_attached_returns_only_the_pages_the_caller_can_read() {
    let fx = Fx::new().await;
    let open = fx.workspace("Open").await;
    let team = fx.restricted(EDITOR, "Team").await;
    let thing = fx.note(EDITOR, &open, "Thing").await;
    let public = fx.note(EDITOR, &open, "Public page").await;
    let private_page = fx.note(EDITOR, &team, "Team page").await;
    let cx = fx.cx_of(EDITOR).await;
    fx.service
        .attach(&cx, &public.key, target(&thing.key))
        .await
        .unwrap();
    fx.service
        .attach(&cx, &private_page.key, target(&thing.key))
        .await
        .unwrap();

    let mine = fx.service.list_attached(&cx, &thing.key).await.unwrap();
    let mut keys: Vec<&str> = mine.iter().map(|n| n.key.as_str()).collect();
    keys.sort_unstable();
    let mut want = vec![public.key.as_str(), private_page.key.as_str()];
    want.sort_unstable();
    assert_eq!(keys, want);

    let theirs = fx
        .service
        .list_attached(&fx.cx_of(OUTSIDER).await, &thing.key)
        .await
        .unwrap();
    assert_eq!(
        theirs.iter().map(|n| n.key.as_str()).collect::<Vec<_>>(),
        [public.key.as_str()]
    );
    // An unknown or unreadable target lists nothing, without an error.
    for reference in ["N-99999", "nonsense", ""] {
        assert!(
            fx.service
                .list_attached(&cx, reference)
                .await
                .unwrap()
                .is_empty()
        );
    }
    // Trashed pages drop out.
    fx.service.trash(&cx, &public.key).await.unwrap();
    let after = fx.service.list_attached(&cx, &thing.key).await.unwrap();
    assert_eq!(after.len(), 1);
}
