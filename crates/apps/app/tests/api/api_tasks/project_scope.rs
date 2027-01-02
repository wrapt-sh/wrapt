//! PJ3 (ADR-0112): Tasks scoped by the real projects registry, through the composed app. Two
//! projects (`halcyon`, `borealis`), Tom a member of `halcyon` only, Maya the workspace admin.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};

/// Isolation on, two projects, Tom in `halcyon`. Returns the project ids.
async fn two_projects(w: &World) -> (Uuid, Uuid) {
    let platform = &w.t.app.platform;
    let system = wrapt_core::Ctx::system("test", w.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = w.cx(MAYA);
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
    // everyone starts in the Default project; Tom's only project is `halcyon`
    platform
        .projects
        .remove_member(&admin, wrapt_projects_api::DEFAULT_PROJECT_ID.into(), TOM)
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    w.tasks.knows_the_settings(&w.t).await;
    (ids[0], ids[1])
}

fn keys(body: &Value) -> Vec<String> {
    let mut keys: Vec<String> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["key"].as_str().unwrap().to_owned())
        .collect();
    keys.sort();
    keys
}

#[tokio::test]
async fn members_non_members_and_admins_see_and_write_their_projects_only() {
    let w = World::new().await;
    let (halcyon, borealis) = two_projects(&w).await;
    let post = |who, body| {
        let w = &w;
        async move {
            w.call(who, "POST", "/api/v1/tasks", "/api/v1/tasks", Some(body))
                .await
        }
    };
    // Tom reaches one project: it is the default. Maya reaches all: she must choose.
    let (status, mine) = post(&w.tom, json!({"title": "Tom's"})).await;
    assert_eq!(status, 201, "{mine}");
    assert_eq!(mine["project"]["slug"], "halcyon");
    assert_eq!(mine["project"]["id"], json!(halcyon));
    let (status, body) = post(&w.maya, json!({"title": "Which one"})).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (422, Some("project.required")),
        "{body}"
    );
    let (status, theirs) = post(&w.maya, json!({"title": "Maya's", "project": "borealis"})).await;
    assert_eq!(status, 201, "{theirs}");
    assert_eq!(theirs["project"]["id"], json!(borealis));
    // Tom cannot name, read or change the other project's work
    let (status, _) = post(&w.tom, json!({"title": "Sneaky", "project": "borealis"})).await;
    assert_eq!(status, 404);
    let get = |who, key: &str| {
        let (w, key) = (&w, key.to_owned());
        async move {
            w.call(
                who,
                "GET",
                "/api/v1/tasks/{key}",
                &format!("/api/v1/tasks/{key}"),
                None,
            )
            .await
            .0
        }
    };
    assert_eq!(get(&w.tom, "T-1").await, 200);
    assert_eq!(get(&w.tom, "T-2").await, 404);
    assert_eq!(get(&w.maya, "T-1").await, 200);
    assert_eq!(get(&w.maya, "T-2").await, 200);
    // lists
    let list = |who, q: &str| {
        let (w, q) = (&w, q.to_owned());
        async move {
            w.call(
                who,
                "GET",
                "/api/v1/tasks",
                &format!("/api/v1/tasks?{q}"),
                None,
            )
            .await
        }
    };
    assert_eq!(keys(&list(&w.tom, "").await.1), ["T-1"]);
    assert_eq!(keys(&list(&w.tom, "project=all").await.1), ["T-1"]);
    assert_eq!(list(&w.tom, "project=borealis").await.0, 404);
    // several projects and no parameter: the project is required
    assert_eq!(list(&w.maya, "").await.0, 422);
    assert_eq!(keys(&list(&w.maya, "project=all").await.1), ["T-1", "T-2"]);
    assert_eq!(keys(&list(&w.maya, "project=borealis").await.1), ["T-2"]);
    // the project rides on the event envelope, so realtime and the inbox reach only members
    let projects: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT acl->>'project_id' FROM events.outbox WHERE type = 'tasks.task.created' ORDER BY occurred_at, id",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        projects,
        [Some(halcyon.to_string()), Some(borealis.to_string())]
    );
}

#[tokio::test]
async fn while_isolation_is_off_old_clients_need_no_project() {
    let w = World::new().await;
    let (status, task) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/tasks",
            "/api/v1/tasks",
            Some(json!({"title": "Old client"})),
        )
        .await;
    assert_eq!(status, 201, "{task}");
    assert_eq!(task["project"]["slug"], "default");
    let (status, listed) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/tasks",
            "/api/v1/tasks?project=default",
            None,
        )
        .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(keys(&listed), ["T-1"]);
}

// ---- :moveToProject --------------------------------------------------------------------------

/// A person of the destination only sees the move; a person of the source only does not (the
/// event carries the destination project alone), and the graph and the search copy follow.
#[tokio::test]
async fn a_moved_task_reaches_destination_members_only_and_follows_in_graph_and_search() {
    use wrapt_authz::Visible;
    use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role};
    use wrapt_events::AclSnapshot;
    use wrapt_realtime::acl::{VisInputs, can_see_inputs};

    let w = World::new().await;
    let (halcyon, borealis) = two_projects(&w).await;
    let (status, task) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks",
            "/api/v1/tasks",
            Some(json!({"title": "Wanderer of the fictional harbour", "project": "halcyon"})),
        )
        .await;
    assert_eq!(status, 201, "{task}");
    w.drain().await;
    let found = |q: &'static str, project: &'static str| {
        let w = &w;
        async move {
            let (status, body) = w
                .call(
                    &w.maya,
                    "GET",
                    "/api/v1/search",
                    &format!("/api/v1/search?q={q}&kinds=task&project={project}"),
                    None,
                )
                .await;
            assert_eq!(status, 200, "{body}");
            super::fixture::refs(&body).len()
        }
    };
    assert_eq!(found("Wanderer", "halcyon").await, 1);
    assert_eq!(found("Wanderer", "borealis").await, 0);

    let (status, moved) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:moveToProject",
            "/api/v1/tasks/T-1:moveToProject",
            Some(json!({"project": "borealis"})),
        )
        .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(moved["project"]["slug"], "borealis");
    w.drain().await;

    // Tom reaches halcyon only: the task is gone from his view
    let get = |who| {
        let w = &w;
        async move {
            w.call(who, "GET", "/api/v1/tasks/{key}", "/api/v1/tasks/T-1", None)
                .await
                .0
        }
    };
    assert_eq!(get(&w.tom).await, 404);
    assert_eq!(get(&w.maya).await, 200);

    // graph and search follow at once
    let graph: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE prefix='T' AND number=1")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, Some(borealis));
    assert_eq!(found("Wanderer", "borealis").await, 1);
    assert_eq!(found("Wanderer", "halcyon").await, 0);

    // the event is stamped with the destination alone: the realtime visibility rule delivers it to
    // destination members and not to source-only members
    let acl: Value = sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type='tasks.task.updated' ORDER BY occurred_at DESC, id DESC LIMIT 1",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(acl["project_id"], json!(borealis), "{acl}");
    let snapshot: AclSnapshot = serde_json::from_value(acl).unwrap();
    assert!(snapshot.also_projects.is_empty());
    let inputs = VisInputs::new(snapshot, "tasks");
    let member = |project: Uuid| {
        Principal::new(MAYA, Role::Member, PrincipalKind::Session)
            .with_projects(ProjectSet::list([project]))
    };
    assert!(can_see_inputs(&member(borealis), &inputs, Visible::Content));
    assert!(!can_see_inputs(&member(halcyon), &inputs, Visible::Content));
}
