//! PJ3 T7 (ADR-0112, plan decision 8): `POST /notes/{key}:moveToProject` through the composed app.
//! Two projects (`halcyon`, `borealis`): Tom in `halcyon` only, Ann in both, Maya the workspace
//! admin.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_projects_api::{NewProject, ProjectId, ProjectRole, ProjectsService};

use crate::api_notes::client::{ANN, Api, Browser, Reply, SPACES, show};
use crate::support::{MAYA, TOM};

const NOTES: &str = "/api/v1/notes";
const NOTE: &str = "/api/v1/notes/{key}";
const MOVE: &str = "/api/v1/notes/{key}:moveToProject";

struct World<'a> {
    api: &'a Api,
    halcyon: Uuid,
    borealis: Uuid,
    admin: Ctx,
}

impl<'a> World<'a> {
    async fn on(api: &'a Api) -> Self {
        let platform = &api.t.app.platform;
        let system = Ctx::system("test", platform.clock.clone());
        platform
            .settings
            .write_guarded(
                &system,
                wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
                json!(true),
            )
            .await
            .unwrap();
        let admin = Ctx::builder(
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
            ids.push(project.id);
        }
        platform
            .projects
            .add_member(&admin, ids[0], TOM, ProjectRole::Member)
            .await
            .unwrap();
        for id in &ids {
            platform
                .projects
                .add_member(&admin, *id, ANN, ProjectRole::Member)
                .await
                .unwrap();
        }
        platform
            .projects
            .remove_member(&admin, wrapt_projects_api::DEFAULT_PROJECT_ID.into(), TOM)
            .await
            .unwrap();
        platform.identity.evict_cached_all();
        Self {
            api,
            halcyon: ids[0].as_uuid(),
            borealis: ids[1].as_uuid(),
            admin,
        }
    }

    async fn post(&self, who: &Browser, template: &str, uri: &str, body: Value) -> Reply {
        self.api
            .call(who, "POST", template, uri, &[], Some(body))
            .await
    }

    async fn get(&self, who: &Browser, key: &str) -> Reply {
        self.api
            .call(who, "GET", NOTE, &format!("{NOTES}/{key}"), &[], None)
            .await
    }

    async fn space(&self, name: &str, kind: &str, project: &str) -> String {
        let r = self
            .post(
                &self.api.maya,
                SPACES,
                SPACES,
                json!({"name": name, "kind": kind, "project": project}),
            )
            .await;
        assert_eq!(r.status, 201, "{}", show(&r));
        r.body["id"].as_str().unwrap().to_owned()
    }

    async fn page(&self, who: &Browser, space: &str, parent: Option<&str>, title: &str) -> String {
        let mut body = json!({"space_id": space, "title": title, "markdown": "Fictional text"});
        if let Some(parent) = parent {
            body["parent"] = json!(parent);
        }
        let r = self.post(who, NOTES, NOTES, body).await;
        assert_eq!(r.status, 201, "{}", show(&r));
        r.body["key"].as_str().unwrap().to_owned()
    }

    async fn mv(&self, who: &Browser, key: &str, body: Value) -> Reply {
        self.post(who, MOVE, &format!("{NOTES}/{key}:moveToProject"), body)
            .await
    }

    /// `(note project, graph project, space)` of a key.
    /// The id of `who`'s private space in `project` (provisioned by the list).
    async fn private_in(&self, who: &Browser, project: &str) -> String {
        let uri = format!("{SPACES}?project={project}");
        let l = self.api.call(who, "GET", SPACES, &uri, &[], None).await;
        assert_eq!(l.status, 200, "{}", show(&l));
        l.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["kind"] == "private")
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .unwrap()
    }

    async fn rows(&self, key: &str) -> (Option<Uuid>, Option<Uuid>, Uuid) {
        let number: i64 = key.trim_start_matches("N-").parse().unwrap();
        let (project, space): (Option<Uuid>, Uuid) =
            sqlx::query_as("SELECT project_id, space_id FROM notes.note WHERE number = $1")
                .bind(number)
                .fetch_one(self.api.t.test.admin())
                .await
                .unwrap();
        let graph: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM graph.entity WHERE prefix = 'N' AND number = $1",
        )
        .bind(number)
        .fetch_one(self.api.t.test.admin())
        .await
        .unwrap();
        (project, graph, space)
    }

    async fn count(&self, event: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type = $1")
            .bind(event)
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_writer_in_both_projects_moves_a_subtree_keeping_key_and_acl() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w.space("Borealis space", "workspace", "borealis").await;
    let root = w.page(&w.api.ann, &h, None, "Moving root").await;
    let child = w.page(&w.api.ann, &h, Some(&root), "Moving child").await;
    let before = w.get(&w.api.ann, &root).await;
    let moved = w
        .mv(
            &w.api.ann,
            &root,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", show(&moved));
    assert_eq!(moved.body["key"], json!(root), "the key is kept");
    assert_eq!(moved.body["project"]["slug"], "borealis");
    assert_eq!(moved.body["space"]["id"], json!(b));
    assert!(moved.body["parent"].is_null(), "the root goes to space top");
    assert_eq!(moved.body["id"], before.body["id"]);
    for key in [&root, &child] {
        let (project, graph, space) = w.rows(key).await;
        assert_eq!(
            (project, graph, space.to_string()),
            (Some(w.borealis), Some(w.borealis), b.clone()),
            "{key}"
        );
    }
    // the child still hangs below the root
    let child_read = w.get(&w.api.ann, &child).await;
    assert_eq!(child_read.status, 200, "{}", show(&child_read));
    assert_eq!(child_read.body["parent"], json!(root));
    assert_eq!(child_read.body["project"]["slug"], "borealis");

    // Tom (halcyon only) loses sight; Maya and Ann keep it
    assert_eq!(w.get(&w.api.tom, &root).await.status, 404);
    assert_eq!(w.get(&w.api.maya, &root).await.status, 200);
}

#[tokio::test]
async fn events_are_stamped_with_the_destination_project_alone() {
    use wrapt_authz::Visible;
    use wrapt_core::principal::{PrincipalKind, ProjectSet, Role};
    use wrapt_events::AclSnapshot;
    use wrapt_realtime::acl::{VisInputs, can_see_inputs};
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w.space("Borealis space", "workspace", "borealis").await;
    let root = w.page(&w.api.ann, &h, None, "Moving root").await;
    let _child = w.page(&w.api.ann, &h, Some(&root), "Moving child").await;
    let r = w
        .mv(
            &w.api.ann,
            &root,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT type, acl FROM events.outbox
         WHERE type IN ('notes.note.moved') OR (type = 'notes.note.updated' AND payload ? 'changes')
         ORDER BY occurred_at DESC, id DESC",
    )
    .fetch_all(w.api.t.test.admin())
    .await
    .unwrap();
    assert!(
        rows.iter().any(|(t, _)| t == "notes.note.moved"),
        "{rows:?}"
    );
    let moved_acl = rows
        .iter()
        .find(|(t, _)| t == "notes.note.moved")
        .map(|(_, a)| a.clone())
        .unwrap();
    assert_eq!(moved_acl["project_id"], json!(w.borealis), "{moved_acl}");
    assert!(moved_acl.get("also_projects").is_none(), "{moved_acl}");
    let snapshot: AclSnapshot = serde_json::from_value(moved_acl).unwrap();
    let inputs = VisInputs::new(snapshot, "notes");
    let member = |project: Uuid| {
        wrapt_core::principal::Principal::new(MAYA, Role::Member, PrincipalKind::Session)
            .with_projects(ProjectSet::list([project]))
    };
    assert!(can_see_inputs(
        &member(w.borealis),
        &inputs,
        Visible::Content
    ));
    assert!(!can_see_inputs(
        &member(w.halcyon),
        &inputs,
        Visible::Content
    ));
    // the descendant's update names the destination alone too
    let child_updates: Vec<Value> = sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'notes.note.updated' AND payload->'changes' ? 'space_id'",
    )
    .fetch_all(w.api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(child_updates.len(), 1);
    assert_eq!(child_updates[0]["project_id"], json!(w.borealis));
    assert!(child_updates[0].get("also_projects").is_none());
}

#[tokio::test]
async fn the_caller_needs_write_in_both_projects_and_the_target_space() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w.space("Borealis space", "workspace", "borealis").await;
    let key = w.page(&w.api.tom, &h, None, "Tom's page").await;
    // Tom is not a member of the target project: the same 404 as an unknown project
    for target in ["borealis", "nowhere"] {
        let r = w
            .mv(&w.api.tom, &key, json!({"project": target, "space_id": b}))
            .await;
        assert_eq!(r.status, 404, "{target}: {}", show(&r));
    }
    // a person outside the source project cannot see the page
    let r = w
        .mv(
            &w.api.gus,
            &key,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", show(&r));
    // a space of another project than the one named is a 422
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "halcyon", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", show(&r));
    assert_eq!(w.rows(&key).await.0, Some(w.halcyon));
    // a read-only member of the target space cannot receive the page
    let ro = w
        .space("Borealis read-only", "restricted", "borealis")
        .await;
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": ro}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", show(&r));
}

#[tokio::test]
async fn a_restricted_target_changes_who_can_see_and_asks_for_confirmation() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w
        .space("Borealis restricted", "restricted", "borealis")
        .await;
    let added = w.api.add_member(&w.api.maya, &b, ANN, "editor").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let key = w.page(&w.api.ann, &h, None, "Open page").await;
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 409, "{}", show(&r));
    assert_eq!(w.rows(&key).await.0, Some(w.halcyon));
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": b, "confirm_visibility_change": true}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    // Tom reaches neither the project nor the restricted space
    assert_eq!(w.get(&w.api.tom, &key).await.status, 404);
    assert_eq!(w.get(&w.api.ann, &key).await.status, 200);
}

#[tokio::test]
async fn private_pages_stay_out_of_other_peoples_spaces_and_a_private_space_is_provisioned() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let _b = w.space("Borealis space", "workspace", "borealis").await;
    // Tom's and Ann's private spaces in halcyon
    let tom_private = w.private_in(&w.api.tom, "halcyon").await;
    let ann_private = w.private_in(&w.api.ann, "halcyon").await;
    let secret = w.page(&w.api.tom, &tom_private, None, "Tom secret").await;
    // into another person's private space: refused (it does not exist for Tom)
    let r = w
        .mv(
            &w.api.tom,
            &secret,
            json!({"project": "halcyon", "space_id": ann_private}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", show(&r));
    // Ann, in both projects, may not take it either
    let r = w
        .mv(
            &w.api.ann,
            &secret,
            json!({"project": "halcyon", "space_id": ann_private}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", show(&r));

    // without `space_id` the page goes to the caller's own private space of the target project;
    // Ann already has one in halcyon; since PJ8a borealis provisions her own there
    let page = w.page(&w.api.ann, &h, None, "Ann page").await;
    let r = w
        .mv(
            &w.api.ann,
            &page,
            json!({"project": "borealis", "confirm_visibility_change": true}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    assert_ne!(r.body["space"]["id"], json!(ann_private));
    // moving back: her private space in halcyon is still the one she had
    let r = w
        .mv(
            &w.api.ann,
            &page,
            json!({"project": "halcyon", "confirm_visibility_change": true}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    assert_eq!(r.body["space"]["id"], json!(ann_private));
}

#[tokio::test]
async fn the_same_space_is_a_no_op_without_an_event() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let key = w.page(&w.api.ann, &h, None, "Stays").await;
    let before = (
        w.count("notes.note.moved").await,
        w.count("notes.note.updated").await,
    );
    let version = w.get(&w.api.ann, &key).await.body["version"].clone();
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "halcyon", "space_id": h}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    assert_eq!(r.body["version"], version);
    assert_eq!(
        before,
        (
            w.count("notes.note.moved").await,
            w.count("notes.note.updated").await
        )
    );
}

#[tokio::test]
async fn an_archived_target_is_409_and_a_disabled_module_is_404() {
    let api = Api::new().await;
    let w = World::on(&api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w.space("Borealis space", "workspace", "borealis").await;
    let key = w.page(&w.api.ann, &h, None, "Stays").await;
    let projects = &w.api.t.app.platform.projects;
    projects
        .archive(&w.admin, ProjectId::from_uuid(w.borealis))
        .await
        .unwrap();
    w.api.t.app.platform.identity.evict_cached_all();
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 409, "{}", show(&r));
    projects
        .restore(&w.admin, ProjectId::from_uuid(w.borealis))
        .await
        .unwrap();
    projects
        .set_module(&w.admin, ProjectId::from_uuid(w.borealis), "notes", false)
        .await
        .unwrap();
    w.api.t.app.platform.identity.evict_cached_all();
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 404, "{}", show(&r));
    assert_eq!(w.rows(&key).await.0, Some(w.halcyon));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_session_of_a_person_outside_the_target_project_is_closed_by_the_move() {
    use crate::api_notes::collab_kit::{Peer, Server};
    use std::time::Duration;
    let s = Server::new().await;
    let w = World::on(&s.api).await;
    let h = w.space("Halcyon space", "workspace", "halcyon").await;
    let b = w.space("Borealis space", "workspace", "borealis").await;
    let key = w.page(&w.api.tom, &h, None, "Shared page").await;
    let note: Uuid = sqlx::query_scalar("SELECT id FROM notes.note WHERE number = 1")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    let mut tom = s.peer(&s.api.tom, TOM, note).await;
    tom.join().await;
    assert!(!tom.is_read_only());
    let r = w
        .mv(
            &w.api.ann,
            &key,
            json!({"project": "borealis", "space_id": b}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", show(&r));
    s.nudge(TOM);
    tom.until(Duration::from_secs(8), |p| p.closed.is_some())
        .await;
    assert_eq!(tom.closed.as_deref(), Some("removed"));
    let _ = Peer::is_read_only;
}
