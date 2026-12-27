//! PJ3 (ADR-0112): Notes scoped by the real projects registry, through the composed app. Two
//! projects (`halcyon`, `borealis`), Tom a member of `halcyon` only, Ann of neither, Maya the
//! workspace admin; the private space per person and project; old clients with isolation off; and
//! collaboration sessions that follow project membership and archiving.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};

use crate::api_notes::client::{Api, Browser, Reply, SPACES, show};
use crate::api_notes::collab_kit::{Peer, Server};
use crate::support::{MAYA, TOM};

const NOTES: &str = "/api/v1/notes";
const QUERY: &str = "/api/v1/notes:query";
const NOTE: &str = "/api/v1/notes/{key}";
const TREE: &str = "/api/v1/notes/spaces/{id}/tree";
const SEARCH: &str = "/api/v1/search";

/// Isolation on, two projects, Tom in `halcyon` only. Returns the project ids.
async fn two_projects(api: &Api) -> (Uuid, Uuid) {
    let platform = &api.t.app.platform;
    let system = wrapt_core::Ctx::system("test", platform.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = wrapt_core::Ctx::builder(
        wrapt_core::Actor::User { user_id: MAYA },
        platform
            .identity
            .principal_for(MAYA, wrapt_core::principal::PrincipalKind::Session)
            .await
            .unwrap()
            .unwrap(),
        platform.clock.clone(),
    )
    .build()
    .unwrap();
    let mut ids = Vec::new();
    for (slug, name) in [("halcyon", "Halcyon"), ("borealis", "Borealis")] {
        let project = platform
            .projects
            .create(
                &admin,
                NewProject {
                    slug: slug.to_owned(),
                    name: name.to_owned(),
                    description: String::new(),
                    currency: None,
                },
            )
            .await
            .unwrap();
        ids.push(project.id.as_uuid());
    }
    platform
        .projects
        .add_member(&admin, ids[0].into(), TOM, ProjectRole::Member)
        .await
        .unwrap();
    platform
        .projects
        .remove_member(&admin, wrapt_projects_api::DEFAULT_PROJECT_ID.into(), TOM)
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    (ids[0], ids[1])
}

async fn get(api: &Api, who: &Browser, template: &str, uri: &str) -> Reply {
    api.call(who, "GET", template, uri, &[], None).await
}

async fn post(api: &Api, who: &Browser, template: &str, uri: &str, body: Value) -> Reply {
    api.call(who, "POST", template, uri, &[], Some(body)).await
}

fn titles(reply: &Reply) -> Vec<String> {
    let mut titles: Vec<String> = reply.body["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{}", show(reply)))
        .iter()
        .map(|i| {
            i["title"]
                .as_str()
                .or_else(|| i["name"].as_str())
                .unwrap()
                .to_owned()
        })
        .collect();
    titles.sort();
    titles
}

async fn space(api: &Api, who: &Browser, name: &str, project: &str) -> String {
    let reply = post(
        api,
        who,
        SPACES,
        SPACES,
        json!({"name": name, "kind": "workspace", "project": project}),
    )
    .await;
    assert_eq!(reply.status, 201, "{}", show(&reply));
    assert_eq!(reply.body["project"]["slug"], project);
    reply.body["id"].as_str().unwrap().to_owned()
}

async fn page(api: &Api, who: &Browser, space: &str, title: &str) -> Reply {
    post(
        api,
        who,
        NOTES,
        NOTES,
        json!({"space_id": space, "title": title, "markdown": format!("# {title}\n\nzebra")}),
    )
    .await
}

#[tokio::test]
async fn spaces_pages_lists_and_search_follow_the_callers_projects() {
    let api = Api::new().await;
    let (halcyon, borealis) = two_projects(&api).await;
    let h_space = space(&api, &api.maya, "Halcyon space", "halcyon").await;
    let b_space = space(&api, &api.maya, "Borealis space", "borealis").await;
    // Maya reaches every project and must choose where a new space goes
    let reply = post(
        &api,
        &api.maya,
        SPACES,
        SPACES,
        json!({"name": "Which", "kind": "workspace"}),
    )
    .await;
    assert_eq!(
        (reply.status, reply.code()),
        (422, "project.required"),
        "{}",
        show(&reply)
    );

    let h_page = page(&api, &api.tom, &h_space, "Halcyon page").await;
    assert_eq!(h_page.status, 201, "{}", show(&h_page));
    assert_eq!(h_page.body["project"]["id"], json!(halcyon));
    let b_page = page(&api, &api.maya, &b_space, "Borealis page").await;
    assert_eq!(b_page.status, 201, "{}", show(&b_page));
    assert_eq!(b_page.body["project"]["id"], json!(borealis));
    let (h_key, b_key) = (
        h_page.body["key"].as_str().unwrap().to_owned(),
        b_page.body["key"].as_str().unwrap().to_owned(),
    );
    // Tom cannot write in, or even name, the other project's space
    assert_eq!(page(&api, &api.tom, &b_space, "Sneaky").await.status, 404);
    let sneaky = post(
        &api,
        &api.tom,
        SPACES,
        SPACES,
        json!({"name": "Sneaky", "kind": "restricted", "project": "borealis"}),
    )
    .await;
    assert_eq!(sneaky.status, 404, "{}", show(&sneaky));

    // get by key
    for (who, key, status) in [
        (&api.tom, &h_key, 200),
        (&api.tom, &b_key, 404),
        (&api.maya, &h_key, 200),
        (&api.maya, &b_key, 200),
        (&api.ann, &h_key, 404),
    ] {
        let uri = format!("{NOTES}/{key}");
        assert_eq!(get(&api, who, NOTE, &uri).await.status, status, "{key}");
    }
    // tree: the space and the `project` parameter
    let tree = |id: &str, q: &str| format!("/api/v1/notes/spaces/{id}/tree{q}");
    assert_eq!(
        get(&api, &api.tom, TREE, &tree(&h_space, "")).await.status,
        200
    );
    assert_eq!(
        get(&api, &api.tom, TREE, &tree(&b_space, "")).await.status,
        404
    );
    assert_eq!(
        get(&api, &api.maya, TREE, &tree(&h_space, "?project=halcyon"))
            .await
            .status,
        200
    );
    assert_eq!(
        get(&api, &api.maya, TREE, &tree(&h_space, "?project=borealis"))
            .await
            .status,
        404,
        "a space of another project than the named one"
    );

    // spaces lists
    let spaces = |q: &str| format!("{SPACES}{q}");
    let workspace = |reply: &Reply| -> Vec<String> {
        reply.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["kind"] == "workspace")
            .map(|s| s["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let l = get(&api, &api.tom, SPACES, &spaces("")).await;
    assert_eq!(workspace(&l), ["Halcyon space"], "{}", show(&l));
    let l = get(&api, &api.tom, SPACES, &spaces("?project=all")).await;
    assert_eq!(workspace(&l), ["Halcyon space"]);
    assert_eq!(
        get(&api, &api.tom, SPACES, &spaces("?project=borealis"))
            .await
            .status,
        404
    );
    let l = get(&api, &api.maya, SPACES, &spaces("?project=borealis")).await;
    assert_eq!(workspace(&l), ["Borealis space"]);
    let mut both = workspace(&get(&api, &api.maya, SPACES, &spaces("?project=all")).await);
    both.sort();
    assert_eq!(both, ["Borealis space", "Halcyon space"]);

    // lists, queries and totals
    let l = get(&api, &api.tom, NOTES, NOTES).await;
    assert_eq!(titles(&l), ["Halcyon page"], "{}", show(&l));
    let l = get(
        &api,
        &api.tom,
        NOTES,
        &format!("{NOTES}?project=all&include_total=true"),
    )
    .await;
    assert_eq!(titles(&l), ["Halcyon page"]);
    assert_eq!(l.body["total"], 1, "the total is scoped: {}", show(&l));
    assert_eq!(
        get(&api, &api.tom, NOTES, &format!("{NOTES}?project=borealis"))
            .await
            .status,
        404
    );
    // several projects and no parameter: the project is required
    for (template, uri) in [(NOTES, NOTES.to_owned()), (SPACES, SPACES.to_owned())] {
        let r = get(&api, &api.maya, template, &uri).await;
        assert_eq!(
            (r.status, r.code()),
            (422, "project.required"),
            "{}",
            show(&r)
        );
    }
    let l = get(&api, &api.maya, NOTES, &format!("{NOTES}?project=all")).await;
    assert_eq!(titles(&l), ["Borealis page", "Halcyon page"]);
    let l = get(
        &api,
        &api.maya,
        NOTES,
        &format!("{NOTES}?project=borealis&sort=title"),
    )
    .await;
    assert_eq!(titles(&l), ["Borealis page"]);
    assert_eq!(l.body["items"][0]["project"]["slug"], "borealis");
    let l = post(
        &api,
        &api.maya,
        QUERY,
        &format!("{QUERY}?project=halcyon"),
        json!({"include_total": true}),
    )
    .await;
    assert_eq!(titles(&l), ["Halcyon page"], "{}", show(&l));
    let l = post(&api, &api.tom, QUERY, QUERY, json!({"include_total": true})).await;
    assert_eq!(
        (titles(&l), l.body["total"].clone()),
        (vec!["Halcyon page".to_owned()], json!(1))
    );
    assert_eq!(
        get(&api, &api.ann, NOTES, NOTES).await.body["items"],
        json!([])
    );

    // search follows the graph's project (the search copy of a page)
    api.drain_events().await;
    let find = |q: &str| format!("{SEARCH}?q={q}&kinds=note");
    let refs = |reply: &Reply| -> Vec<String> {
        let mut refs: Vec<String> = reply.body["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|g| g["items"].as_array().cloned().unwrap_or_default())
            .map(|i| i["ref"].as_str().unwrap().to_owned())
            .collect();
        refs.sort();
        refs
    };
    let found = get(&api, &api.tom, SEARCH, &find("zebra")).await;
    assert_eq!(
        refs(&found),
        std::slice::from_ref(&h_key),
        "{}",
        show(&found)
    );
    let found = get(&api, &api.maya, SEARCH, &find("zebra")).await;
    let mut both = vec![h_key, b_key];
    both.sort();
    assert_eq!(refs(&found), both, "{}", show(&found));
}

#[tokio::test]
async fn a_private_space_is_provisioned_per_owner_and_project() {
    let api = Api::new().await;
    let (_halcyon, _borealis) = two_projects(&api).await;
    // Tom reaches halcyon only: his private space is created there on first use
    let l = get(&api, &api.tom, SPACES, SPACES).await;
    let privates: Vec<&Value> = l.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "private")
        .collect();
    assert_eq!(privates.len(), 1, "{}", show(&l));
    assert_eq!(privates[0]["project"]["slug"], "halcyon");
    // and it is only listed for its own project
    let none = get(&api, &api.tom, SPACES, &format!("{SPACES}?project=halcyon")).await;
    assert_eq!(none.status, 200);

    // Maya gets hers in the project she names; since PJ8a the private space is per person and
    // project, so a second project provisions its own
    let first = get(
        &api,
        &api.maya,
        SPACES,
        &format!("{SPACES}?project=halcyon"),
    )
    .await;
    assert_eq!(first.status, 200, "{}", show(&first));
    assert!(
        first.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "private" && s["project"]["slug"] == "halcyon")
    );
    let second = get(
        &api,
        &api.maya,
        SPACES,
        &format!("{SPACES}?project=borealis"),
    )
    .await;
    assert_eq!(second.status, 200, "{}", show(&second));
    assert!(
        second.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["kind"] == "private" && s["project"]["slug"] == "borealis")
    );
    // an unnamed list never fails on it
    assert_eq!(
        get(&api, &api.maya, SPACES, &format!("{SPACES}?project=all"))
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn while_isolation_is_off_old_clients_need_no_project() {
    let api = Api::new().await;
    let made = post(
        &api,
        &api.tom,
        SPACES,
        SPACES,
        json!({"name": "Old client", "kind": "restricted"}),
    )
    .await;
    assert_eq!(made.status, 201, "{}", show(&made));
    assert_eq!(made.body["project"]["slug"], "default");
    let id = made.body["id"].as_str().unwrap().to_owned();
    let created = page(&api, &api.tom, &id, "Old page").await;
    assert_eq!(created.status, 201, "{}", show(&created));
    assert_eq!(created.body["project"]["slug"], "default");
    let l = get(&api, &api.maya, NOTES, &format!("{NOTES}?project=default")).await;
    assert_eq!(l.status, 200, "{}", show(&l));
    // every list still works unscoped
    assert_eq!(get(&api, &api.tom, NOTES, NOTES).await.status, 200);
    assert_eq!(get(&api, &api.tom, SPACES, SPACES).await.status, 200);
}

const WAIT: Duration = Duration::from_secs(8);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_collaboration_session_follows_project_membership_and_archiving() {
    let s = Server::new().await;
    // the page is made while isolation is off (old clients name no project)
    let (space, note) = s.page("workspace", &[]).await;
    let (_halcyon, _borealis) = two_projects(&s.api).await;
    // the page row is made in `halcyon`, Tom's project
    let projects = &s.api.t.app.platform.projects;
    let admin = {
        let p = &s.api.t.app.platform;
        wrapt_core::Ctx::builder(
            wrapt_core::Actor::User { user_id: MAYA },
            p.identity
                .principal_for(MAYA, wrapt_core::principal::PrincipalKind::Session)
                .await
                .unwrap()
                .unwrap(),
            p.clock.clone(),
        )
        .build()
        .unwrap()
    };
    let halcyon: Uuid =
        sqlx::query_scalar("SELECT id FROM projects.project WHERE slug = 'halcyon'")
            .fetch_one(s.api.t.test.admin())
            .await
            .unwrap();
    for table in ["space", "note"] {
        let sql = format!(
            "UPDATE notes.{table} SET project_id = $1 WHERE {} = $2",
            if table == "space" { "id" } else { "space_id" }
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(halcyon)
            .bind(space)
            .execute(s.api.t.test.admin())
            .await
            .unwrap();
    }
    s.api.t.app.platform.identity.evict_cached_all();

    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    tom.join().await;
    assert!(!tom.is_read_only());
    tom.insert(0, "halcyon words").await;
    tom.await_saved().await;

    // archiving the project makes the open session read-only at the next evaluation
    projects.archive(&admin, halcyon.into()).await.unwrap();
    s.nudge(TOM);
    tom.until(WAIT, Peer::is_read_only).await;
    projects.restore(&admin, halcyon.into()).await.unwrap();
    s.nudge(TOM);
    tom.until(WAIT, |p| !p.is_read_only()).await;

    // removing Tom from the project closes his session: the page no longer exists for him
    projects
        .remove_member(&admin, halcyon.into(), TOM)
        .await
        .unwrap();
    s.api.t.app.platform.identity.evict_cached_all();
    s.nudge(TOM);
    tom.until(WAIT, |p| p.closed.is_some()).await;
    assert_eq!(tom.closed.as_deref(), Some("removed"));
    // a join of a person outside the project gets nothing either
    let mut again = s.peer(&s.api.tom, TOM, note).await;
    again.pump(Duration::from_millis(300)).await;
    assert!(again.joined.is_none());
}

/// An administrator's `project=all` leaves out the projects where Notes
/// is switched off.
#[tokio::test]
async fn an_admins_all_lists_skip_projects_where_notes_is_off() {
    let api = Api::new().await;
    let (_, borealis) = two_projects(&api).await;
    let h_space = space(&api, &api.maya, "Halcyon space", "halcyon").await;
    let b_space = space(&api, &api.maya, "Borealis space", "borealis").await;
    assert_eq!(
        page(&api, &api.maya, &h_space, "Halcyon page").await.status,
        201
    );
    assert_eq!(
        page(&api, &api.maya, &b_space, "Borealis page")
            .await
            .status,
        201
    );
    let platform = &api.t.app.platform;
    let admin = wrapt_core::Ctx::system("test", platform.clock.clone());
    platform
        .projects
        .set_module(
            &admin,
            wrapt_projects_api::ProjectId::from_uuid(borealis),
            "notes",
            false,
        )
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    let l = get(&api, &api.maya, NOTES, &format!("{NOTES}?project=all")).await;
    assert_eq!(titles(&l), ["Halcyon page"], "{}", show(&l));
    let l = get(&api, &api.maya, SPACES, &format!("{SPACES}?project=all")).await;
    let names: Vec<&str> = l.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["kind"] == "workspace")
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Halcyon space"], "{}", show(&l));
}

/// Page sharing (NTS-FR-91) stays inside the page's project: somebody outside it cannot be given
/// the page, and a person who leaves the project loses it, although the share stays.
#[tokio::test]
async fn a_page_is_shared_with_members_of_its_project_only() {
    use crate::api_notes::client::ANN;
    const SHARES: &str = "/api/v1/notes/{key}/shares";
    let api = Api::new().await;
    let (halcyon, _) = two_projects(&api).await;
    let space = space(&api, &api.maya, "Halcyon space", "halcyon").await;
    let team = post(
        &api,
        &api.maya,
        SPACES,
        SPACES,
        json!({"name": "Closed", "kind": "restricted", "project": "halcyon"}),
    )
    .await;
    let team = team.body["id"].as_str().unwrap().to_owned();
    let shared = page(&api, &api.maya, &team, "Offer").await;
    let key = shared.body["key"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/notes/{key}/shares");
    let give = async |user: wrapt_core::id::UserId| {
        let body = json!({"user_id": user, "role": "viewer"});
        post(&api, &api.maya, SHARES, &uri, body).await
    };
    let refused = give(ANN).await;
    assert_eq!(
        (refused.status, &refused.body["errors"][0]["code"]),
        (422, &json!("not_in_project")),
        "{}",
        show(&refused)
    );
    let given = give(TOM).await;
    assert_eq!(given.status, 201, "{}", show(&given));
    let read = format!("/api/v1/notes/{key}");
    assert_eq!(get(&api, &api.tom, NOTE, &read).await.status, 200);

    let platform = &api.t.app.platform;
    let admin = crate::support::session_cx(&api.t, MAYA, wrapt_core::principal::Role::Admin, 60);
    let member = platform
        .projects
        .remove_member(&admin, halcyon.into(), TOM)
        .await;
    member.unwrap();
    platform.identity.evict_cached_all();
    assert_eq!(get(&api, &api.tom, NOTE, &read).await.status, 404);
    let list = get(
        &api,
        &api.tom,
        "/api/v1/notes/shared",
        "/api/v1/notes/shared?project=all",
    )
    .await;
    assert_eq!(list.body["pages"], json!([]), "{}", show(&list));
    let _ = space;
}
