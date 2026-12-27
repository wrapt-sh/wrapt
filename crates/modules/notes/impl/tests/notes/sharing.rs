//! Sharing one page with people (NTS-FR-91): who may share and with whom, what each role gives,
//! what the person must not learn, how a share follows moves, the trash and the restore, and that
//! a removal closes the page at once for a principal resolved before it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::{PolicyMode, ProjectSet};
use wrapt_notes_api::{MoveNote, Note, NotesError, SpaceRole};

use crate::support::pages::{create, to_space};
use crate::support::{ADMIN, Fx, GUEST, user};

const OWNER: u128 = 2;
const ANN: u128 = 3;
const BOB: u128 = 4;
const STRANGER: u128 = 5;

fn under(parent: &Note, confirm: bool) -> MoveNote {
    MoveNote {
        parent: Some(Some(parent.key.clone())),
        confirm_visibility_change: confirm,
        ..MoveNote::default()
    }
}

fn to_top(confirm: bool) -> MoveNote {
    MoveNote {
        parent: Some(None),
        confirm_visibility_change: confirm,
        ..MoveNote::default()
    }
}

/// A private tree: `Hidden parent` > `Offer` > `Appendix`, and `Diary` next to the parent.
struct Tree {
    parent: Note,
    offer: Note,
    appendix: Note,
    diary: Note,
}

async fn private_tree(fx: &Fx) -> Tree {
    let space = fx.private(OWNER).await;
    let parent = fx.note(OWNER, &space, "Hidden parent").await;
    let offer = fx.child(OWNER, &space, Some(&parent), "Offer").await;
    let appendix = fx.child(OWNER, &space, Some(&offer), "Appendix").await;
    let diary = fx.note(OWNER, &space, "Diary").await;
    Tree {
        parent,
        offer,
        appendix,
        diary,
    }
}

/// Every read route of a page.
fn read_routes(key: &str) -> Vec<String> {
    [
        "",
        "/content",
        "/content?format=prosemirror",
        "/export",
        "/edits",
        "/shares",
    ]
    .iter()
    .map(|tail| format!("/api/v1/notes/{key}{tail}"))
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shared_page_opens_with_its_sub_pages_and_nothing_else() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    fx.assert_acls().await;

    let ann = fx.caller(ANN).await;
    for page in [&t.offer, &t.appendix] {
        for path in read_routes(&page.key) {
            assert_eq!(ann.get(&path).await.0, 200, "{path}");
        }
    }
    for page in [&t.parent, &t.diary] {
        for path in read_routes(&page.key) {
            assert_eq!(ann.get(&path).await.0, 404, "{path}");
        }
    }
    let offer = ann.ok(&format!("/api/v1/notes/{}", t.offer.key)).await;
    assert_eq!(offer["role"], "viewer");
    assert_eq!(offer["space_role"], Value::Null);
    assert_eq!(offer["share_count"], 1);
    let appendix = ann.ok(&format!("/api/v1/notes/{}", t.appendix.key)).await;
    assert_eq!(appendix["parent"], t.offer.key.as_str());
    assert_eq!(appendix["breadcrumbs"].as_array().unwrap().len(), 1);

    // Nobody else reads it, an organisation admin included.
    for other in [ADMIN, BOB, GUEST] {
        let caller = fx.caller(other).await;
        for path in read_routes(&t.offer.key) {
            assert_eq!(caller.get(&path).await.0, 404, "{other} {path}");
        }
        assert_eq!(caller.shared().await, Vec::<String>::new());
    }
    // The space stays closed: its tree and its members.
    let space = t.offer.space.id;
    for tail in ["tree", "members"] {
        let path = format!("/api/v1/notes/spaces/{space}/{tail}");
        assert_eq!(ann.get(&path).await.0, 404, "{path}");
    }
}

/// Somebody who got one sub-page must not learn what is above it or where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_names_neither_the_teamspace_nor_the_pages_above() {
    let fx = Fx::new().await;
    let space = fx.restricted(OWNER, "Nightjar teamspace").await;
    let top = fx.note(OWNER, &space, "Acquisition of Osprey").await;
    let page = fx.child(OWNER, &space, Some(&top), "Open questions").await;
    let child = fx.child(OWNER, &space, Some(&page), "Answers").await;
    // Bob has it through the page above, Ann has the sub-page only.
    fx.share(OWNER, &top, BOB, "commenter").await;
    fx.share(OWNER, &page, ANN, "editor").await;
    // An edit of Ann's: a sub-page, whose answer is written by the create path.
    let ann = fx.caller(ANN).await;
    let (status, made) = ann
        .send(
            "POST",
            "/api/v1/notes",
            Some(json!({"space_id": space.id, "parent": page.key, "title": "Mine"})),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let (status, changed) = ann
        .send(
            "PATCH",
            &format!("/api/v1/notes/{}", page.key),
            Some(json!({"title": "Open questions, again"})),
        )
        .await;
    assert_eq!(status, 200, "{changed}");

    let mut seen = vec![made.clone(), changed];
    for key in [
        &page.key,
        &child.key,
        &made["key"].as_str().unwrap().to_owned(),
    ] {
        for path in read_routes(key) {
            seen.push(ann.ok(&path).await);
        }
    }
    for path in [
        "/api/v1/notes/shared",
        "/api/v1/notes?limit=100",
        "/api/v1/notes/spaces",
        "/api/v1/notes/trash",
    ] {
        seen.push(ann.ok(path).await);
    }
    for body in &seen {
        let text = body.to_string();
        for hidden in ["Nightjar", "Osprey", &format!("\"{}\"", top.key)] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
    }
    let note = ann.ok(&format!("/api/v1/notes/{}", page.key)).await;
    assert_eq!(note["space"]["name"], Value::Null);
    assert_eq!(note["parent"], Value::Null);
    assert_eq!(note["breadcrumbs"], json!([]));

    // Bob is in the list as somebody from above, without the page he comes from.
    let shares = ann.ok(&format!("/api/v1/notes/{}/shares", page.key)).await;
    let items = shares["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{shares}");
    assert_eq!(items[0]["user_id"], json!(user(ANN)));
    assert_eq!(items[0]["inherited"], false);
    assert_eq!(items[1]["user_id"], json!(user(BOB)));
    assert_eq!(items[1]["inherited"], true);
    assert_eq!(items[1]["from"], Value::Null);
    assert_eq!(shares["can_manage"], false);
    assert_eq!(shares["private_owner_id"], Value::Null);
    // Who can open the page above reads its name there.
    let owner = fx.caller(OWNER).await;
    let shares = owner
        .ok(&format!("/api/v1/notes/{}/shares", page.key))
        .await;
    assert_eq!(
        shares["items"][1]["from"],
        json!({"key": top.key, "title": "Acquisition of Osprey"})
    );
    assert_eq!(shares["can_manage"], true);
    let note = owner.ok(&format!("/api/v1/notes/{}", page.key)).await;
    assert_eq!(note["space"]["name"], "Nightjar teamspace");
    assert_eq!(note["space_role"], "admin");
    assert_eq!(note["share_count"], 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_role_does_what_it_says_and_the_space_keeps_the_rest() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    let space = t.offer.space.id;
    for (role, writes) in [("viewer", false), ("commenter", false), ("editor", true)] {
        let who = BOB;
        fx.share(OWNER, &t.offer, who, role).await;
        let bob = fx.caller(who).await;
        let path = format!("/api/v1/notes/{}", t.offer.key);
        assert_eq!(bob.ok(&path).await["role"], role);
        let expected = |yes: u16| if writes { yes } else { 403 };
        let rename = bob.send("PATCH", &path, Some(json!({"title": role}))).await;
        assert_eq!(rename.0, expected(200), "{role}: {}", rename.1);
        let child = json!({"space_id": space, "parent": t.offer.key, "title": "Sub"});
        let made = bob.send("POST", "/api/v1/notes", Some(child)).await;
        assert_eq!(made.0, expected(201), "{role}: {}", made.1);

        // What the space decides stays with the space, whatever the role.
        let refused = [
            (
                "PATCH",
                String::new(),
                Some(json!({"agent_policy": "read_only"})),
            ),
            ("DELETE", String::new(), None),
            (
                "POST",
                ":move".to_owned(),
                Some(json!({"parent": null, "confirm_visibility_change": true})),
            ),
            (
                "POST",
                ":move".to_owned(),
                Some(json!({"after": t.diary.key})),
            ),
            (
                "POST",
                "/shares".to_owned(),
                Some(json!({"user_id": user(STRANGER), "role": "viewer"})),
            ),
            (
                "PATCH",
                format!("/shares/{}", user(who).as_uuid()),
                Some(json!({"role": "editor"})),
            ),
            ("DELETE", format!("/shares/{}", user(who).as_uuid()), None),
        ];
        for (method, tail, body) in refused {
            let (status, reply) = bob.send(method, &format!("{path}{tail}"), body).await;
            assert_eq!(status, 403, "{role} {method} {tail}: {reply}");
        }
        // Nothing at the top of the space, and nothing under a page that is not shared.
        for parent in [Value::Null, json!(t.diary.key)] {
            let body = json!({"space_id": space, "parent": parent, "title": "No"});
            let (status, reply) = bob.send("POST", "/api/v1/notes", Some(body)).await;
            assert_eq!(status, 404, "{role}: {reply}");
        }
        fx.unshare(OWNER, &t.offer, who).await;
    }
    // The page an Editor made belongs to the space: it went with the share, the owner has it.
    let tree = fx.outline(OWNER, &fx.private(OWNER).await).await;
    assert!(tree.iter().any(|(_, title, _)| title == "Sub"), "{tree:?}");
    assert_eq!(fx.caller(BOB).await.shared().await, Vec::<String>::new());
    fx.assert_acls().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_raises_a_role_and_never_lowers_one() {
    let fx = Fx::new().await;
    let space = fx.restricted(OWNER, "Team").await;
    fx.member(&space, OWNER, ANN, SpaceRole::Viewer).await;
    fx.member(&space, OWNER, BOB, SpaceRole::Editor).await;
    let page = fx.note(OWNER, &space, "Plan").await;
    fx.share(OWNER, &page, ANN, "editor").await;
    fx.share(OWNER, &page, BOB, "viewer").await;
    let path = format!("/api/v1/notes/{}", page.key);
    for who in [ANN, BOB] {
        let note = fx.caller(who).await.ok(&path).await;
        assert_eq!(note["role"], "editor", "{who}");
        assert_eq!(note["space"]["name"], "Team");
        // The rows of the teamspace's tree say it too.
        let tree = format!("/api/v1/notes/spaces/{}/tree", space.id);
        let tree = fx.caller(who).await.ok(&tree).await;
        assert_eq!(tree["items"][0]["role"], "editor", "{who}");
        // They reach it through the teamspace: it is not in their Shared section.
        assert_eq!(fx.caller(who).await.shared().await, Vec::<String>::new());
    }
    // A workspace space: the page is open to everybody; the share only adds a role.
    let open = fx.workspace("Product").await;
    let page = fx.note(ADMIN, &open, "Roadmap").await;
    fx.share(ADMIN, &page, ANN, "commenter").await;
    let path = format!("/api/v1/notes/{}", page.key);
    assert_eq!(fx.caller(ANN).await.ok(&path).await["role"], "editor");
    assert_eq!(fx.caller(STRANGER).await.ok(&path).await["share_count"], 1);
    assert_eq!(fx.caller(GUEST).await.get(&path).await.0, 404);
    fx.assert_acls().await;
}

/// Who may share: the owner of a private page, the people who manage a teamspace. Nobody else,
/// and never an agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_who_manages_the_space_shares_and_never_an_agent() {
    let fx = Fx::new().await;
    let space = fx.restricted(OWNER, "Team").await;
    fx.member(&space, OWNER, ANN, SpaceRole::Editor).await;
    let page = fx.note(OWNER, &space, "Plan").await;
    let ann = fx.caller(ANN).await;
    assert_eq!(ann.share(&page.key, BOB, "viewer").await.0, 403);
    let stranger = fx.caller(STRANGER).await;
    assert_eq!(stranger.share(&page.key, BOB, "viewer").await.0, 404);

    let private = fx.private(OWNER).await;
    let mine = fx.note(OWNER, &private, "Mine").await;
    fx.share(OWNER, &mine, ANN, "viewer").await;
    let agent = fx
        .agent_cx_resolved(OWNER, "TH-7", PolicyMode::Direct)
        .await;
    let agent = fx.caller_for(agent.principal());
    assert_eq!(agent.share(&mine.key, BOB, "viewer").await.0, 403);
    assert_eq!(agent.set_role(&mine.key, ANN, "editor").await.0, 403);
    assert_eq!(agent.unshare(&mine.key, ANN).await.0, 403);
    let shares = agent
        .ok(&format!("/api/v1/notes/{}/shares", mine.key))
        .await;
    assert_eq!(shares["can_manage"], false);
    assert_eq!(shares["private_owner_id"], json!(user(OWNER)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_is_shared_only_with_people_who_can_get_it() {
    let fx = Fx::new().await;
    let private = fx.private(OWNER).await;
    let page = fx.note(OWNER, &private, "Mine").await;
    let owner = fx.caller(OWNER).await;
    let code = |reply: &(u16, Value)| {
        (
            reply.0,
            reply.1["errors"][0]["code"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    };
    let refused = |c: &str| (422, c.to_owned());
    assert_eq!(
        code(&owner.share(&page.key, 99, "viewer").await),
        refused("unknown_user")
    );
    assert_eq!(
        code(&owner.share(&page.key, GUEST, "viewer").await),
        refused("guest")
    );
    assert_eq!(
        code(&owner.share(&page.key, OWNER, "viewer").await),
        refused("has_access")
    );
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE id = $1")
        .bind(user(BOB).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        code(&owner.share(&page.key, BOB, "viewer").await),
        refused("unknown_user")
    );
    // A role a share cannot give.
    assert_eq!(owner.share(&page.key, ANN, "admin").await.0, 400);
    assert_eq!(owner.share(&page.key, ANN, "viewer").await.0, 201);
    assert_eq!(owner.share(&page.key, ANN, "editor").await.0, 409);
    assert_eq!(owner.set_role(&page.key, STRANGER, "editor").await.0, 404);
    assert_eq!(owner.unshare(&page.key, STRANGER).await.0, 404);
    fx.assert_acls().await;
}

/// The page's project is the outer wall (ADR-0112): somebody outside it is refused, and a person
/// who leaves the project loses the page although the share stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_never_crosses_the_project() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "editor").await;
    let elsewhere = fx.add_project("beta", "Beta").await;
    let ann = fx.cx_of(ANN).await;
    let outside = fx.caller_for(
        &ann.principal()
            .clone()
            .with_projects(ProjectSet::list([elsewhere])),
    );
    for path in read_routes(&t.offer.key) {
        assert_eq!(outside.get(&path).await.0, 404, "{path}");
    }
    assert_eq!(
        outside.ok("/api/v1/notes/shared?project=all").await["pages"],
        json!([])
    );
}

/// From the commit on the page is closed, also for a principal that was resolved before and
/// still holds the share's id (identity caches it for 30 seconds).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_share_closes_the_page_at_once() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "editor").await;
    let before = fx.caller(ANN).await;
    let agent = fx.agent_cx_resolved(ANN, "TH-7", PolicyMode::Direct).await;
    let agent = fx.caller_for(agent.principal());
    for caller in [&before, &agent] {
        assert_eq!(
            caller.shared().await,
            [t.offer.key.clone(), t.appendix.key.clone()]
        );
    }
    fx.unshare(OWNER, &t.offer, ANN).await;
    fx.assert_acls().await;
    let now = fx.caller(ANN).await;
    for (caller, rename) in [(&before, 404), (&agent, 403), (&now, 404)] {
        for page in [&t.offer, &t.appendix] {
            for path in read_routes(&page.key) {
                assert_eq!(caller.get(&path).await.0, 404, "{path}");
            }
        }
        assert_eq!(caller.shared().await, Vec::<String>::new());
        // An agent's rename is refused before the page is looked up, shared or not.
        let body = json!({"title": "Too late"});
        let path = format!("/api/v1/notes/{}", t.offer.key);
        assert_eq!(caller.send("PATCH", &path, Some(body)).await.0, rename);
        let child = json!({"space_id": t.offer.space.id, "parent": t.offer.key});
        assert_eq!(
            caller.send("POST", "/api/v1/notes", Some(child)).await.0,
            404
        );
        let list = caller.ok("/api/v1/notes?limit=100").await;
        assert_eq!(list["items"], json!([]));
    }
    // The graph (search, chips, links, comments, activity) says the same.
    let ann = fx.cx_of(ANN).await;
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_notes::SCHEMA, &ann)
        .await
        .unwrap();
    let acls = fx
        .graph
        .entity_acl(&mut tx, ann.principal(), &[t.offer.id.as_uuid()])
        .await
        .unwrap();
    assert!(acls.is_empty());
}

/// The agents of a person read what the person reads through a share, and no more (owner
/// decision, 2026-12-20). A private page that is not shared stays with the owner's agents.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_read_what_their_person_reads() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    let agent = fx.agent_cx_resolved(ANN, "TH-7", PolicyMode::Direct).await;
    let agent = fx.caller_for(agent.principal());
    let path = format!("/api/v1/notes/{}", t.offer.key);
    assert_eq!(agent.ok(&path).await["role"], "viewer");
    for page in [&t.parent, &t.diary] {
        assert_eq!(
            agent.get(&format!("/api/v1/notes/{}", page.key)).await.0,
            404
        );
    }
    // No more than the person: a Viewer's agent does not write.
    let child =
        json!({"space_id": t.offer.space.id, "parent": t.offer.key, "title": "By an agent"});
    let refused = agent
        .send("POST", "/api/v1/notes", Some(child.clone()))
        .await;
    assert_eq!(refused.0, 403, "{}", refused.1);
    // A grant limited to other pages does not reach it.
    let mut limited = fx
        .agent_cx_resolved(ANN, "TH-8", PolicyMode::Direct)
        .await
        .principal()
        .clone();
    limited.agent = fx
        .agent_cx_limited(ANN, &[(t.diary.id.as_uuid(), &t.diary.key)])
        .principal()
        .agent
        .clone();
    let limited = fx.caller_for(&limited);
    assert_eq!(limited.get(&path).await.0, 404);
    assert_eq!(limited.shared().await, Vec::<String>::new());

    // An Editor's agent follows the page's agent policy (NTS-FR-92).
    let (status, _) = fx
        .caller(OWNER)
        .await
        .set_role(&t.offer.key, ANN, "editor")
        .await;
    assert_eq!(status, 200);
    let made = agent
        .send("POST", "/api/v1/notes", Some(child.clone()))
        .await;
    assert_eq!(made.0, 201, "{}", made.1);
    let (status, _) = fx
        .caller(OWNER)
        .await
        .send("PATCH", &path, Some(json!({"agent_policy": "read_only"})))
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        agent.send("POST", "/api/v1/notes", Some(child)).await.0,
        403
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shared_section_lists_both_directions_as_a_tree() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    let theirs = fx.private(BOB).await;
    let from_bob = fx.note(BOB, &theirs, "From Bob").await;
    let below = fx.child(BOB, &theirs, Some(&from_bob), "Below").await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    fx.share(OWNER, &t.offer, BOB, "editor").await;
    fx.share(BOB, &from_bob, OWNER, "commenter").await;

    let list = fx.caller(OWNER).await.ok("/api/v1/notes/shared").await;
    let pages = list["pages"].as_array().unwrap();
    let of = |key: &str| pages.iter().find(|p| p["key"] == key).unwrap();
    assert_eq!(pages.len(), 4, "{list}");
    // Mine: at the top although it has a parent, which is not shared.
    let mine = of(&t.offer.key);
    assert_eq!(mine["parent"], Value::Null);
    assert_eq!(mine["mine"], true);
    assert_eq!(mine["role"], "admin");
    assert_eq!(mine["child_count"], 1);
    assert_eq!(mine["share"]["people"], 2);
    assert_eq!(mine["share"]["by"], json!(user(OWNER)));
    let sub = of(&t.appendix.key);
    assert_eq!(sub["parent"], t.offer.key.as_str());
    assert_eq!(sub["share"], Value::Null);
    let other = of(&from_bob.key);
    assert_eq!(other["mine"], false);
    assert_eq!(other["role"], "commenter");
    assert_eq!(other["share"]["by"], json!(user(BOB)));
    assert_eq!(of(&below.key)["parent"], from_bob.key.as_str());

    // The tree of my own space marks what I shared, so the sidebar can move it.
    let space = fx.private(OWNER).await;
    let tree = fx
        .caller(OWNER)
        .await
        .ok(&format!("/api/v1/notes/spaces/{}/tree", space.id))
        .await;
    let shared: Vec<&str> = tree["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["shared"] == true)
        .map(|n| n["key"].as_str().unwrap())
        .collect();
    assert_eq!(shared, [t.offer.key.as_str()]);
    // Another project has none of them.
    fx.add_project("beta", "Beta").await;
    let none = fx
        .caller(OWNER)
        .await
        .ok("/api/v1/notes/shared?project=beta")
        .await;
    assert_eq!(none["pages"], json!([]));
}

/// The events say who got the page and carry no version, so every open client reads it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_share_events_carry_the_new_acl_and_no_version() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    let owner = fx.caller(OWNER).await;
    assert_eq!(owner.set_role(&t.offer.key, ANN, "editor").await.0, 200);
    // The same role again writes nothing.
    assert_eq!(owner.set_role(&t.offer.key, ANN, "editor").await.0, 200);
    let share: Uuid = sqlx::query_scalar("SELECT id FROM notes.page_share")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    fx.unshare(OWNER, &t.offer, ANN).await;
    let only = |mut events: Vec<Value>| {
        assert_eq!(events.len(), 1);
        events.remove(0)
    };
    let shared = only(fx.events_of("notes.note.shared").await);
    let changed = only(fx.events_of("notes.note.share_role_changed").await);
    let unshared = only(fx.events_of("notes.note.unshared").await);
    let ann = user(ANN).as_uuid();
    assert_eq!(shared["payload"], json!({"user_id": ann, "role": "viewer"}));
    assert_eq!(
        changed["payload"],
        json!({"user_id": ann, "from": "viewer", "to": "editor"})
    );
    assert_eq!(
        unshared["payload"],
        json!({"user_id": ann, "role": "editor"})
    );
    for event in [&shared, &changed, &unshared] {
        assert_eq!(event["subject_version"], Value::Null, "{event}");
    }
    let principals = |event: &Value| event["acl"]["principals"].to_string();
    assert!(principals(&shared).contains(&share.to_string()));
    assert!(!principals(&unshared).contains(&share.to_string()));
    // Sharing is not an edit.
    let note = owner.ok(&format!("/api/v1/notes/{}", t.offer.key)).await;
    assert_eq!(note["version"], json!(t.offer.version));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_move_that_changes_who_can_open_a_page_is_confirmed() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    let ann = fx.caller(ANN).await;
    let diary = format!("/api/v1/notes/{}", t.diary.key);

    // Under the shared page.
    let refused = fx.move_to(OWNER, &t.diary, under(&t.offer, false)).await;
    assert!(
        matches!(refused, Err(NotesError::Conflict(_))),
        "{refused:?}"
    );
    assert_eq!(
        ann.get(&diary).await.0,
        404,
        "a refused move changes nothing"
    );
    fx.assert_acls().await;
    fx.move_to(OWNER, &t.diary, under(&t.offer, true))
        .await
        .unwrap();
    assert_eq!(ann.get(&diary).await.0, 200);
    fx.assert_acls().await;
    // Inside the shared tree nothing changes, so nothing is asked.
    fx.move_to(OWNER, &t.diary, under(&t.appendix, false))
        .await
        .unwrap();
    // Out of it: closed at once, for a principal resolved before the move too.
    let refused = fx.move_to(OWNER, &t.diary, to_top(false)).await;
    assert!(
        matches!(refused, Err(NotesError::Conflict(_))),
        "{refused:?}"
    );
    fx.move_to(OWNER, &t.diary, to_top(true)).await.unwrap();
    for caller in [&ann, &fx.caller(ANN).await] {
        for path in read_routes(&t.diary.key) {
            assert_eq!(caller.get(&path).await.0, 404, "{path}");
        }
    }
    fx.assert_acls().await;
    // Order among the same siblings never asks.
    let after = MoveNote {
        after: Some(t.parent.key.clone()),
        ..MoveNote::default()
    };
    fx.move_to(OWNER, &t.diary, after).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_keeps_its_own_shares_in_another_space_and_hides_its_parents_in_events() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    let team = fx.restricted(OWNER, "Team").await;
    let home = fx.note(OWNER, &team, "Secret home").await;
    fx.share(OWNER, &t.parent, BOB, "viewer").await;
    fx.share(OWNER, &t.offer, ANN, "commenter").await;
    let input = MoveNote {
        space_id: Some(team.id),
        parent: Some(Some(home.key.clone())),
        confirm_visibility_change: true,
        ..MoveNote::default()
    };
    fx.move_to(OWNER, &t.offer, input).await.unwrap();
    fx.assert_acls().await;
    // Ann's own share came along with the sub-page, Bob's was on the page above.
    let ann = fx.caller(ANN).await;
    for page in [&t.offer, &t.appendix] {
        assert_eq!(ann.get(&format!("/api/v1/notes/{}", page.key)).await.0, 200);
        let bob = fx.caller(BOB).await;
        assert_eq!(bob.get(&format!("/api/v1/notes/{}", page.key)).await.0, 404);
    }
    // Everybody who can read the page can read its events, now or after a later share: no
    // parent's key is in them, also when the page has no share of its own.
    fx.move_to(OWNER, &t.diary, under(&t.parent, true))
        .await
        .unwrap();
    for moved in fx.events_of("notes.note.moved").await {
        assert_eq!(moved["payload"]["from_parent"], Value::Null, "{moved}");
        assert_eq!(moved["payload"]["to_parent"], Value::Null, "{moved}");
    }
    // Where the whole project reads the pages, the event still says where one went.
    let open = fx.workspace("Product").await;
    let (a, b) = (
        fx.note(OWNER, &open, "A").await,
        fx.note(OWNER, &open, "B").await,
    );
    fx.move_to(OWNER, &b, under(&a, false)).await.unwrap();
    let moved = fx.events_of("notes.note.moved").await.remove(2);
    assert_eq!(moved["payload"]["to_parent"], a.key.as_str());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trash_belongs_to_the_space_and_a_restore_shares_again() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.parent, BOB, "viewer").await;
    fx.share(OWNER, &t.offer, ANN, "editor").await;
    let ann = fx.caller(ANN).await;
    let cx = fx.cx_of(OWNER).await;
    fx.service.trash(&cx, &t.offer.key).await.unwrap();
    fx.assert_acls().await;
    let key = &t.offer.key;
    assert_eq!(ann.get(&format!("/api/v1/notes/{key}")).await.0, 404);
    assert_eq!(ann.ok("/api/v1/notes/trash").await["items"], json!([]));
    assert_eq!(ann.shared().await, Vec::<String>::new());
    let restore = format!("/api/v1/notes/{key}:restore");
    assert_eq!(ann.send("POST", &restore, None).await.0, 404);
    // Who had it is told that it is gone.
    let trashed = fx.events_of("notes.note.trashed").await.remove(0);
    assert_eq!(trashed["acl"]["principals"].as_array().unwrap().len(), 3);

    fx.service.restore(&cx, key).await.unwrap();
    fx.assert_acls().await;
    assert_eq!(ann.shared().await, [key.clone(), t.appendix.key.clone()]);
    assert_eq!(fx.caller(BOB).await.shared().await.len(), 3);

    // Removed while the page is in the trash is not possible there; after a restore it is.
    fx.service.trash(&cx, key).await.unwrap();
    let owner = fx.caller(OWNER).await;
    assert_eq!(owner.unshare(key, ANN).await.0, 404);
    // The parent loses its share while the page is away: the restored page follows.
    fx.unshare(OWNER, &t.parent, BOB).await;
    fx.service.restore(&cx, key).await.unwrap();
    fx.assert_acls().await;
    assert_eq!(fx.caller(BOB).await.shared().await, Vec::<String>::new());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_goes_with_the_page_to_another_project() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    let beta = fx.add_project("beta", "Beta").await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    let owner = fx.caller(OWNER).await;
    let path = format!("/api/v1/notes/{}:moveToProject", t.offer.key);
    let (status, reply) = owner
        .send(
            "POST",
            &path,
            Some(json!({"project": "beta", "confirm_visibility_change": true})),
        )
        .await;
    assert_eq!(status, 200, "{reply}");
    fx.assert_acls().await;
    let ann = fx.cx_of(ANN).await.principal().clone();
    let read = format!("/api/v1/notes/{}", t.offer.key);
    let member = fx.caller_for(&ann.clone().with_projects(ProjectSet::list([beta])));
    assert_eq!(member.get(&read).await.0, 200);
    let first = t.offer.project.as_ref().unwrap().id;
    let outsider = fx.caller_for(&ann.with_projects(ProjectSet::list([first])));
    assert_eq!(outsider.get(&read).await.0, 404);
}

/// A tree that grew after it was shared can still be taken back (it can be larger than a move).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_share_of_a_tree_that_outgrew_a_move_is_removed() {
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    fx.share(OWNER, &t.offer, ANN, "viewer").await;
    // 1,100 more sub-pages, as their creation leaves them: page and graph rows with the ACL.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO notes.note (id, number, visibility, acl_principals, space_id, parent_id, rank,
            title, owner_id, created_at, created_by, created_via, updated_at, updated_by,
            updated_via, project_id)
         SELECT gen_random_uuid(), 100000 + g, n.visibility, n.acl_principals, n.space_id, n.id,
            'z' || lpad(g::text, 6, '0'), 'Grown ' || g, n.owner_id, n.created_at, n.created_by,
            n.created_via, n.updated_at, n.updated_by, n.updated_via, n.project_id
           FROM notes.note n, generate_series(1, 1100) g WHERE n.id = '{id}';
         CREATE TEMP TABLE grown_entity AS SELECT * FROM graph.entity WHERE id = '{id}';
         ",
        id = t.offer.id
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name FROM information_schema.columns
          WHERE table_schema = 'graph' AND table_name = 'entity' AND is_generated = 'NEVER'
          ORDER BY ordinal_position",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let values: Vec<String> = columns
        .iter()
        .map(|c| match c.as_str() {
            "id" => "n.id".to_owned(),
            "number" => "n.number".to_owned(),
            "canonical_ref" => "'N-' || n.number".to_owned(),
            other => format!("e.{other}"),
        })
        .collect();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO graph.entity ({}) SELECT {} FROM notes.note n, graph.entity e
          WHERE n.number > 100000 AND e.id = '{}'",
        columns.join(", "),
        values.join(", "),
        t.offer.id
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(fx.caller(ANN).await.shared().await.len(), 1102);
    fx.unshare(OWNER, &t.offer, ANN).await;
    assert_eq!(fx.caller(ANN).await.shared().await, Vec::<String>::new());
    fx.assert_acls().await;
}

/// Sharing and unsharing against creating, moving and restoring sub-pages: whatever comes first,
/// no page is left with the id of a removed share or without that of a live one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_changes_leave_the_acl_of_the_tree_right() {
    let fx = std::sync::Arc::new(Fx::new().await);
    let t = std::sync::Arc::new(private_tree(&fx).await);
    let space = fx.private(OWNER).await;
    for round in 0..8 {
        let sharing = {
            let (fx, t) = (fx.clone(), t.clone());
            tokio::spawn(async move {
                fx.share(OWNER, &t.offer, ANN, "viewer").await;
                if round % 2 == 0 {
                    fx.unshare(OWNER, &t.offer, ANN).await;
                }
            })
        };
        let writing = {
            let (fx, t, space) = (fx.clone(), t.clone(), space.clone());
            tokio::spawn(async move {
                let cx = fx.cx_of(OWNER).await;
                let made = fx
                    .service
                    .create(&cx, create(&space, Some(&t.offer), "Racing"))
                    .await
                    .unwrap();
                fx.service.trash(&cx, &made.key).await.unwrap();
                fx.service.restore(&cx, &made.key).await.unwrap();
                fx.move_to(OWNER, &made, under(&t.diary, true))
                    .await
                    .unwrap();
                fx.move_to(OWNER, &made, under(&t.appendix, true))
                    .await
                    .unwrap();
            })
        };
        sharing.await.unwrap();
        writing.await.unwrap();
        fx.assert_acls().await;
        if round % 2 != 0 {
            fx.unshare(OWNER, &t.offer, ANN).await;
            fx.assert_acls().await;
        }
    }
    let _ = to_space;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_takes_at_most_a_hundred_people() {
    use wrapt_core::principal::Role;
    let fx = Fx::new().await;
    let t = private_tree(&fx).await;
    let ids: Vec<u128> = (1000..1100).collect();
    let text: Vec<(String, String, String)> = ids
        .iter()
        .map(|n| {
            (
                format!("extra{n}@wrapt.example"),
                format!("@extra{n}"),
                format!("Extra {n}"),
            )
        })
        .collect();
    let seeds: Vec<wrapt_identity::SeedUser<'_>> = ids
        .iter()
        .zip(&text)
        .map(|(n, (email, handle, name))| wrapt_identity::SeedUser {
            id: user(*n),
            email,
            handle,
            display_name: name,
            role: Role::Member,
        })
        .collect();
    fx.identity.seed_users(&seeds).await.unwrap();
    sqlx::query(
        "INSERT INTO notes.page_share (id, note_id, user_id, role, created_at, created_by)
         SELECT gen_random_uuid(), $1, u.id, 'viewer', now(), $2 FROM identity.\"user\" u
          WHERE u.email LIKE 'extra%'",
    )
    .bind(t.offer.id.as_uuid())
    .bind(user(OWNER).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let (status, reply) = fx
        .caller(OWNER)
        .await
        .share(&t.offer.key, ANN, "viewer")
        .await;
    assert_eq!(
        (status, reply["errors"][0]["code"].as_str()),
        (422, Some("too_many")),
        "{reply}"
    );
}
