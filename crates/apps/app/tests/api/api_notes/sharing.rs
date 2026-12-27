//! A shared page (NTS-FR-91) on the ways to it that other modules own: search, references, links,
//! visits, comments, files, the Inbox and the live connection. Each is asked as somebody without
//! the page, as the person it is shared with, and after the share is removed.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::UserStatus;

use crate::api_notes::client::{ANN, Api, Browser, Reply, show};
use crate::api_notes::collab_kit::{Peer, Server};
use crate::support::{MAYA, TOM, session_cx};

const PAGE: &str = "/api/v1/notes/{key}";
const SHARES: &str = "/api/v1/notes/{key}/shares";
const SHARE: &str = "/api/v1/notes/{key}/shares/{user_id}";
const WAIT: Duration = Duration::from_secs(8);

async fn get(api: &Api, who: &Browser, template: &str, uri: &str) -> Reply {
    api.call(who, "GET", template, uri, &[], None).await
}

async fn share(api: &Api, who: &Browser, key: &str, with: UserId, role: &str) {
    let uri = format!("/api/v1/notes/{key}/shares");
    let body = json!({"user_id": with, "role": role});
    let reply = api.call(who, "POST", SHARES, &uri, &[], Some(body)).await;
    assert_eq!(reply.status, 201, "{}", show(&reply));
}

async fn unshare(api: &Api, who: &Browser, key: &str, with: UserId) {
    let uri = format!("/api/v1/notes/{key}/shares/{}", with.as_uuid());
    let reply = api.call(who, "DELETE", SHARE, &uri, &[], None).await;
    assert_eq!(reply.status, 204, "{}", show(&reply));
}

async fn private_space(api: &Api, who: &Browser) -> String {
    api.list(who)
        .await
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A page under `parent` (or at the top); returns its key and id.
async fn page(
    api: &Api,
    who: &Browser,
    space: &str,
    parent: Option<&str>,
    title: &str,
    markdown: &str,
) -> (String, Uuid) {
    let reply = api
        .call(
            who,
            "POST",
            "/api/v1/notes",
            "/api/v1/notes",
            &[],
            Some(
                json!({"space_id": space, "parent": parent, "title": title, "markdown": markdown}),
            ),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", show(&reply));
    (
        reply.body["key"].as_str().unwrap().to_owned(),
        reply.body["id"].as_str().unwrap().parse().unwrap(),
    )
}

async fn found(api: &Api, who: &Browser, word: &str) -> Vec<String> {
    let uri = format!("/api/v1/search?q={word}&kinds=note");
    let reply = get(api, who, "/api/v1/search", &uri).await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    let mut refs: Vec<String> = reply.body["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|g| g["items"].as_array().cloned().unwrap_or_default())
        .map(|i| i["ref"].as_str().unwrap().to_owned())
        .collect();
    refs.sort();
    refs
}

/// What the resolver says about `keys`: the state and the title of each.
async fn chips(api: &Api, who: &Browser, keys: &[&str]) -> Vec<(String, Value)> {
    let uri = format!("/api/v1/refs:resolve?refs={}", keys.join(","));
    let reply = get(api, who, "/api/v1/refs:resolve", &uri).await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["state"].as_str().unwrap().to_owned(), i["title"].clone()))
        .collect()
}

#[tokio::test]
async fn search_chips_links_and_visits_follow_the_share() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Nightjar team", "restricted").await;
    let team = team.body["id"].as_str().unwrap().to_owned();
    let (top, _) = page(&api, &api.tom, &team, None, "Osprey deal", "okapi budget").await;
    let (offer, _) = page(&api, &api.tom, &team, Some(&top), "Offer", "okapi price").await;
    let (below, _) = page(&api, &api.tom, &team, Some(&offer), "Terms", "okapi terms").await;
    // Both name the sub-page; only one of them is shared.
    let (linked, _) = page(
        &api,
        &api.tom,
        &team,
        Some(&offer),
        "Linked",
        &format!("See [[{below}]]"),
    )
    .await;
    let (secret, _) = page(
        &api,
        &api.tom,
        &team,
        None,
        "Osprey secret",
        &format!("See [[{below}]]"),
    )
    .await;
    api.drain_events().await;
    let sorted = |mut keys: Vec<String>| {
        keys.sort();
        keys
    };

    assert!(found(&api, &api.ann, "okapi").await.is_empty());
    share(&api, &api.tom, &offer, ANN, "viewer").await;
    api.drain_events().await;

    // Search finds what is shared, says nothing of where it is, and nobody else finds it.
    assert_eq!(
        found(&api, &api.ann, "okapi").await,
        sorted(vec![offer.clone(), below.clone()])
    );
    let uri = "/api/v1/search?q=okapi&kinds=note";
    let hits = get(&api, &api.ann, "/api/v1/search", uri).await;
    let text = hits.body.to_string();
    for hidden in ["Nightjar", "Osprey", &format!("\"{top}\"")] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    assert!(found(&api, &api.maya, "okapi").await.is_empty());

    // Chips: the shared page with its title, the pages around it without.
    let states = chips(&api, &api.ann, &[&offer, &below, &top, &secret]).await;
    assert_eq!(states[0], ("active".to_owned(), json!("Offer")));
    assert_eq!(states[1], ("active".to_owned(), json!("Terms")));
    for hidden in &states[2..] {
        assert_ne!(hidden.0, "active");
        assert_eq!(hidden.1, Value::Null);
    }
    // Backlinks: from the shared page, not from the other one.
    let links = async |who: &Browser| {
        let uri = format!("/api/v1/refs/{below}/links");
        get(&api, who, "/api/v1/refs/{ref}/links", &uri).await
    };
    let seen = links(&api.ann).await;
    assert_eq!(seen.status, 200, "{}", show(&seen));
    let text = seen.body.to_string();
    assert!(text.contains(&linked), "{text}");
    assert!(!text.contains(&format!("\"{secret}\"")), "{text}");

    // A visit, and Recents after it.
    let visit = async |who: &Browser, key: &str| {
        let body = Some(json!({"ref": key}));
        let path = "/api/v1/me/visits";
        api.call(who, "POST", path, path, &[], body).await.status
    };
    // What Recents shows: the pages of the visits, read by ref.
    let recent = async |who: &Browser| {
        let uri = "/api/v1/me/visits?prefix=N&project=all";
        let reply = get(&api, who, "/api/v1/me/visits", uri).await;
        let items = reply.body["items"].as_array().unwrap();
        let refs: Vec<&str> = items.iter().map(|i| i["ref"].as_str().unwrap()).collect();
        let uri = format!("/api/v1/notes?q=ref:{}&project=all", refs.join(","));
        let reply = get(&api, who, "/api/v1/notes", &uri).await;
        assert_eq!(reply.status, 200, "{}", show(&reply));
        reply.body["items"].as_array().unwrap().len()
    };
    assert_eq!(visit(&api.ann, &below).await, 204);
    assert_eq!(visit(&api.ann, &top).await, 404);
    assert_eq!(recent(&api.ann).await, 1);

    // Removed: at once, before any event is consumed.
    unshare(&api, &api.tom, &offer, ANN).await;
    assert!(found(&api, &api.ann, "okapi").await.is_empty());
    for (state, title) in chips(&api, &api.ann, &[&offer, &below]).await {
        assert_ne!(state, "active");
        assert_eq!(title, Value::Null);
    }
    assert_eq!(links(&api.ann).await.status, 404);
    assert_eq!(visit(&api.ann, &below).await, 404);
    assert_eq!(recent(&api.ann).await, 0);
    api.drain_events().await;
    assert!(found(&api, &api.ann, "okapi").await.is_empty());
    // The people of the teamspace keep everything.
    assert_eq!(found(&api, &api.tom, "okapi").await.len(), 3);
}

#[tokio::test]
async fn comments_mentions_and_files_follow_the_share() {
    let api = Api::with_files().await;
    let space = private_space(&api, &api.tom).await;
    let (key, id) = page(&api, &api.tom, &space, None, "Offer", "Text").await;
    let file = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO files.object (id, bucket, key, owner_ref, owner_id, owner_prefix, purpose,
            filename, content_type, size_bytes, status, created_by, created_at, updated_at, ready_at)
         VALUES ($1, 'fictional-notes-test', $2, $3, $4, $5, 'attachment', 'offer.pdf',
            'application/pdf', 10, 'ready', $6, now(), now(), now())",
    )
    .bind(file)
    .bind(format!("notes/note/{id}/{file}/v1"))
    .bind(&key)
    .bind(id)
    .bind(format!("notes/note/{id}/"))
    .bind(TOM.as_uuid())
    .execute(api.t.test.admin())
    .await
    .unwrap();

    let comment = async |who: &Browser, body: &str| {
        let path = "/api/v1/comments";
        let body = Some(json!({"subject": key, "body_md": body}));
        api.call(who, "POST", path, path, &[], body).await.status
    };
    let comments = async |who: &Browser| {
        let uri = format!("/api/v1/comments?subject={key}");
        get(&api, who, "/api/v1/comments", &uri).await.status
    };
    let download = async |who: &Browser| {
        let uri = format!("/api/v1/files/{file}/content");
        get(&api, who, "/api/v1/files/{id}/content", &uri)
            .await
            .status
    };
    let upload = async |who: &Browser| {
        let path = "/api/v1/files/uploads";
        let body = json!({"filename": "fictional.png", "content_type": "image/png", "size": 64,
            "purpose": "attachment", "owner_ref": key});
        api.call(who, "POST", path, path, &[], Some(body))
            .await
            .status
    };
    let mentioned = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE recipient_id = $1")
            .bind(ANN.as_uuid())
            .fetch_one(api.t.test.admin())
            .await
            .unwrap()
    };

    // Nothing without the share, an administrator included.
    for who in [&api.ann, &api.maya] {
        assert_eq!(comment(who, "Hello").await, 404);
        assert_eq!(comments(who).await, 404);
        assert_eq!(download(who).await, 404);
        assert_eq!(upload(who).await, 404);
    }
    for (role, may_comment, may_write) in [
        ("viewer", 403, 403),
        ("commenter", 201, 403),
        ("editor", 201, 201),
    ] {
        share(&api, &api.tom, &key, ANN, role).await;
        assert_eq!(comment(&api.ann, "Looks good").await, may_comment, "{role}");
        assert_eq!(comments(&api.ann).await, 200, "{role}");
        assert_eq!(download(&api.ann).await, 302, "{role}");
        assert_eq!(upload(&api.ann).await, may_write, "{role}");
        unshare(&api, &api.tom, &key, ANN).await;
        assert_eq!(comment(&api.ann, "Too late").await, 404, "{role}");
        assert_eq!(comments(&api.ann).await, 404, "{role}");
        assert_eq!(download(&api.ann).await, 404, "{role}");
        assert_eq!(upload(&api.ann).await, 404, "{role}");
    }

    // Mentioned after the share is gone: nobody is told about a page they cannot open.
    api.drain_events().await;
    let before = mentioned().await;
    assert_eq!(comment(&api.tom, "What do you think, @ann?").await, 201);
    api.drain_events().await;
    assert_eq!(mentioned().await, before);
}

#[tokio::test]
async fn the_person_gets_one_inbox_item_that_names_no_hidden_page() {
    let api = Api::new().await;
    let team = api.create(&api.tom, "Nightjar team", "restricted").await;
    let team = team.body["id"].as_str().unwrap().to_owned();
    let (top, _) = page(&api, &api.tom, &team, None, "Osprey deal", "").await;
    let (offer, _) = page(&api, &api.tom, &team, Some(&top), "Offer", "").await;
    share(&api, &api.tom, &offer, ANN, "viewer").await;
    let items = async |who: &Browser| -> Vec<Value> {
        let path = "/api/v1/inbox/items";
        let reply = get(&api, who, path, path).await;
        assert_eq!(reply.status, 200, "{}", show(&reply));
        reply.body["items"].as_array().unwrap().clone()
    };
    api.drain_events().await;
    let ann = items(&api.ann).await;
    assert_eq!(ann.len(), 1, "{ann:?}");
    assert_eq!(ann[0]["type_id"], "notes.shared");
    assert_eq!(ann[0]["title"], format!("[[{offer}]] was shared with you"));
    assert_eq!(ann[0]["subject_ref"], offer);
    let text = json!(ann).to_string();
    for hidden in ["Nightjar", "Osprey", &format!("\"{top}\"")] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    // The person who shared, and everybody else, hear nothing.
    assert!(items(&api.tom).await.is_empty());
    assert!(items(&api.maya).await.is_empty());

    // Another role and the removal raise nothing more, and the page's title is gone with it.
    let uri = format!("/api/v1/notes/{offer}/shares/{}", ANN.as_uuid());
    let role = Some(json!({"role": "editor"}));
    let changed = api.call(&api.tom, "PATCH", SHARE, &uri, &[], role).await;
    assert_eq!(changed.status, 200, "{}", show(&changed));
    unshare(&api, &api.tom, &offer, ANN).await;
    api.drain_events().await;
    let after = items(&api.ann).await;
    assert!(after.len() <= 1, "{after:?}");
    assert!(!json!(after).to_string().contains("Offer"), "{after:?}");
    // Shared again with the same person: no second item.
    share(&api, &api.tom, &offer, ANN, "viewer").await;
    api.drain_events().await;
    assert_eq!(items(&api.ann).await.len(), 1);
}

/// The live editing connection (ADR-0032): the share gives the role, a change of the role is seen
/// in the open session, and the removal closes it, on a sub-page too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_editor_follows_the_share() {
    let s = Server::new().await;
    let space = private_space(&s.api, &s.api.tom).await;
    let (key, _) = page(&s.api, &s.api.tom, &space, None, "Offer", "").await;
    // A sub-page whose document the peers of the kit can write.
    let space: Uuid = space.parse().unwrap();
    let below = s.raw_note_ranked(space, "private", 7001, "a1").await;
    let parent: Uuid = sqlx::query_scalar("SELECT id FROM notes.note WHERE 'N-' || number = $1")
        .bind(&key)
        .fetch_one(s.api.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE notes.note SET parent_id = $2, owner_id = $3, acl_principals = ARRAY[$3]::uuid[]
          WHERE id = $1",
    )
    .bind(below)
    .bind(parent)
    .bind(TOM.as_uuid())
    .execute(s.api.t.test.admin())
    .await
    .unwrap();
    // The kit writes the page's row only; sharing also changes its entry in the graph.
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility,
                                   acl_principals, project_id)
         SELECT $1, prefix, 7001, module, entity_type, title, visibility, acl_principals, project_id
           FROM graph.entity WHERE id = $2",
    )
    .bind(below)
    .bind(parent)
    .execute(s.api.t.test.admin())
    .await
    .unwrap();

    share(&s.api, &s.api.tom, &key, ANN, "editor").await;
    let mut tom = s.peer(&s.api.tom, TOM, below).await;
    let mut ann = s.peer(&s.api.ann, ANN, below).await;
    tom.join().await;
    ann.join().await;
    assert!(!ann.is_read_only());
    assert_eq!(ann.joined.as_ref().unwrap()["role"], "editor");
    ann.insert(0, "from Ann").await;
    ann.await_saved().await;
    assert_eq!(s.stored(below).await, "from Ann");

    let uri = format!("/api/v1/notes/{key}/shares/{}", ANN.as_uuid());
    let role = Some(json!({"role": "viewer"}));
    let changed = s
        .api
        .call(&s.api.tom, "PATCH", SHARE, &uri, &[], role)
        .await;
    assert_eq!(changed.status, 200, "{}", show(&changed));
    ann.until(WAIT, Peer::is_read_only).await;
    ann.insert(0, "not any more ").await;
    ann.await_saved().await;
    assert_eq!(s.stored(below).await, "from Ann");

    unshare(&s.api, &s.api.tom, &key, ANN).await;
    ann.until(WAIT, |p| p.closed.is_some()).await;
    assert_eq!(ann.closed.as_deref(), Some("removed"));
    tom.insert(0, "after her ").await;
    tom.await_saved().await;
    ann.pump(Duration::from_millis(300)).await;
    assert!(!ann.text().contains("after her"));
}

/// A repeated request with the same key gets the same answer, also for somebody who cannot open the
/// page above (the replay guard asks for every page the answer names), and nothing once the share
/// is removed.
#[tokio::test]
async fn a_retry_works_below_a_page_the_person_cannot_open() {
    let api = Api::new().await;
    let space = private_space(&api, &api.tom).await;
    let (top, _) = page(&api, &api.tom, &space, None, "Osprey plans", "").await;
    let (key, _) = page(&api, &api.tom, &space, Some(&top), "Offer", "").await;
    share(&api, &api.tom, &key, ANN, "editor").await;
    let uri = format!("/api/v1/notes/{key}");
    let rename = async || {
        let header = [("idempotency-key", "fictional-rename-1")];
        let body = json!({"title": "Offer, second draft"});
        api.call(&api.ann, "PATCH", PAGE, &uri, &header, Some(body))
            .await
    };
    let first = rename().await;
    assert_eq!(first.status, 200, "{}", show(&first));
    assert!(first.body["parent"].is_null(), "{}", first.body);
    let again = rename().await;
    assert_eq!(again.status, 200, "{}", show(&again));
    assert_eq!(again.body, first.body);

    unshare(&api, &api.tom, &key, ANN).await;
    let late = rename().await;
    assert!(
        [404, 409].contains(&late.status),
        "no replay: {}",
        show(&late)
    );
    assert!(!late.body.to_string().contains("second draft"));
}

/// A deactivated person has no access; a share they gave or were given stays as it was, and the
/// people a page is shared with keep it when its owner is deactivated.
#[tokio::test]
async fn deactivation_takes_no_share_away() {
    let api = Api::new().await;
    let space = private_space(&api, &api.tom).await;
    let (key, _) = page(&api, &api.tom, &space, None, "Offer", "").await;
    share(&api, &api.tom, &key, ANN, "editor").await;
    let deactivate = async |user: UserId| {
        let admin = session_cx(&api.t, MAYA, Role::Admin, 60);
        let identity = &api.t.app.platform.identity;
        identity
            .set_status(&admin, user, UserStatus::Deactivated)
            .await
            .unwrap();
    };
    let uri = format!("/api/v1/notes/{key}");
    let path = "/api/v1/notes/{key}";

    // The owner first: Ann keeps the page, and nobody can change who it is shared with, an
    // administrator included.
    deactivate(TOM).await;
    let read = get(&api, &api.ann, path, &uri).await;
    assert_eq!(read.status, 200, "{}", show(&read));
    let admin = get(&api, &api.maya, path, &uri).await;
    assert_eq!(admin.status, 404, "{}", show(&admin));
    let own = format!("/api/v1/notes/{key}/shares/{}", ANN.as_uuid());
    let reply = api.call(&api.ann, "DELETE", SHARE, &own, &[], None).await;
    assert_eq!(reply.status, 403, "{}", show(&reply));

    deactivate(ANN).await;
    let refused = get(&api, &api.ann, path, &uri).await;
    assert_eq!(refused.status, 401, "{}", show(&refused));
    let shares: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.page_share")
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(shares, 1);
}
