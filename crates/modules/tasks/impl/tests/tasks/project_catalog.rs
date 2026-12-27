//! PJ3 T3 (ADR-0112): labels, task types and custom field definitions belong to a project. Two
//! fictional projects (`alpha`, `beta`); the seed catalog belongs to the first (Default) project.

use crate::support::http::{Api, Reply};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_projects_api::DEFAULT_PROJECT_ID;

const LABELS: &str = "/api/v1/tasks/labels";
const TYPES: &str = "/api/v1/tasks/types";

fn names(r: &Reply) -> Vec<String> {
    assert_eq!(r.status, 200, "{}", r.body);
    let mut out: Vec<String> = r
        .body
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap().to_owned())
        .collect();
    out.sort();
    out
}

async fn labels(api: &Api, token: &str, project: Option<&str>) -> Reply {
    let uri = match project {
        Some(p) => format!("{LABELS}?project={p}"),
        None => LABELS.to_owned(),
    };
    api.call(token, "GET", LABELS, &uri, &[], None).await
}

async fn label_row(api: &Api, name: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT project_id FROM tasks.label WHERE lower(name)=lower($1)")
        .bind(name)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

async fn made(api: &Api, token: &str, project: &str, labels: &[&str]) -> Reply {
    api.create(
        token,
        json!({"title": "Labelled", "project": project, "labels": labels}),
    )
    .await
}

async fn post_label(api: &Api, token: &str, project: Option<&str>, name: &str) -> Reply {
    let uri = match project {
        Some(p) => format!("{LABELS}?project={p}"),
        None => LABELS.to_owned(),
    };
    api.call(
        token,
        "POST",
        LABELS,
        &uri,
        &[],
        Some(json!({"name": name})),
    )
    .await
}

#[tokio::test]
async fn a_label_made_by_name_belongs_to_the_tasks_project() {
    let api = Api::new().await;
    assert_eq!(made(&api, "tok-pa", "alpha", &["bug"]).await.status, 201);
    assert_eq!(made(&api, "tok-pb", "beta", &["docs"]).await.status, 201);
    assert_eq!(label_row(&api, "bug").await, Some(api.alpha));
    assert_eq!(label_row(&api, "docs").await, Some(api.beta));
    // the same name again in the same project is the same label
    assert_eq!(made(&api, "tok-pa", "alpha", &["BUG"]).await.status, 201);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.label WHERE lower(name)='bug'")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn a_label_name_used_in_another_project_is_its_own_label_after_the_index_swap() {
    // PJ8a: the global label name index is gone; the per-project one lets projects reuse names.
    let api = Api::new().await;
    assert_eq!(made(&api, "tok-pa", "alpha", &["bug"]).await.status, 201);
    let r = post_label(&api, "tok-pb", Some("beta"), "Bug").await;
    assert_eq!(r.status, 201, "{}", r.body);
    // by name from a task create, the same name resolves to the project's own label
    assert_eq!(made(&api, "tok-pb", "beta", &["bug"]).await.status, 201);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.label WHERE lower(name)='bug'")
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 2, "one label per project");
}

#[tokio::test]
async fn the_label_list_is_per_project_and_hides_other_projects() {
    let api = Api::new().await;
    made(&api, "tok-pa", "alpha", &["bug"]).await;
    made(&api, "tok-pb", "beta", &["docs"]).await;
    assert_eq!(names(&labels(&api, "tok-pa", None).await), ["bug"]);
    assert_eq!(names(&labels(&api, "tok-pa", Some("alpha")).await), ["bug"]);
    assert_eq!(names(&labels(&api, "tok-pb", None).await), ["docs"]);
    // a member of two projects: no parameter is `422 project.required`; `all`
    // lists both, one name lists one
    let r = labels(&api, "tok-pab", None).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "project.required"),
        "{}",
        r.body
    );
    assert_eq!(
        names(&labels(&api, "tok-pab", Some("all")).await),
        ["bug", "docs"]
    );
    assert_eq!(
        names(&labels(&api, "tok-pab", Some("beta")).await),
        ["docs"]
    );
    let r = labels(&api, "tok-padmin", None).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "project.required"),
        "{}",
        r.body
    );
    assert_eq!(
        names(&labels(&api, "tok-padmin", Some("all")).await),
        ["bug", "docs"]
    );
    // a project the caller does not reach is the same 404 as an unknown one
    for (token, project) in [
        ("tok-pa", "beta"),
        ("tok-pb", "alpha"),
        ("tok-pa", "nowhere"),
    ] {
        let r = labels(&api, token, Some(project)).await;
        assert_eq!(r.status, 404, "{token} {project}: {}", r.body);
    }
    // a person with no project parameter while isolation is off sees the first project's
    let r = labels(&api, "tok-ann", None).await;
    assert_eq!(names(&r), Vec::<String>::new());
    let r = api
        .create("tok-ann", json!({"title": "Plain", "labels": ["plain"]}))
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(names(&labels(&api, "tok-ann", None).await), ["plain"]);
    assert_eq!(label_row(&api, "plain").await, Some(DEFAULT_PROJECT_ID));
}

#[tokio::test]
async fn a_label_is_created_in_the_named_project_and_a_member_of_two_must_name_it() {
    let api = Api::new().await;
    let r = post_label(&api, "tok-pa", None, "one").await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(label_row(&api, "one").await, Some(api.alpha));
    let r = post_label(&api, "tok-pab", None, "two").await;
    assert_eq!(
        (r.status, r.code()),
        (422, "project.required"),
        "{}",
        r.body
    );
    let r = post_label(&api, "tok-pab", Some("beta"), "two").await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(label_row(&api, "two").await, Some(api.beta));
    // a non-member cannot write in a project, nor name it
    assert_eq!(
        post_label(&api, "tok-pa", Some("beta"), "three")
            .await
            .status,
        404
    );
    // an archived project is read-only
    api.fx.directory.archive(api.beta);
    let r = post_label(&api, "tok-pb", Some("beta"), "four").await;
    assert_eq!(
        (r.status, r.code()),
        (409, "project.archived"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn label_administration_stays_inside_the_labels_project() {
    let api = Api::new().await;
    made(&api, "tok-pa", "alpha", &["bug"]).await;
    made(&api, "tok-pb", "beta", &["docs"]).await;
    made(&api, "tok-pa", "alpha", &["defect"]).await;
    let ids: Vec<(String, Uuid)> = sqlx::query_as("SELECT name, id FROM tasks.label")
        .fetch_all(api.fx.test.admin())
        .await
        .unwrap();
    let id = |n: &str| ids.iter().find(|(name, _)| name == n).unwrap().1;
    let patch = |token: &str, id: Uuid, body: Value| {
        let (api, token) = (&api, token.to_owned());
        async move {
            api.call(
                &token,
                "PATCH",
                "/api/v1/tasks/labels/{id}",
                &format!("{LABELS}/{id}"),
                &[],
                Some(body),
            )
            .await
        }
    };
    // an administrator of alpha only cannot see or change beta's label
    let r = patch("tok-aadmin", id("docs"), json!({"color": "#111111"})).await;
    assert_eq!(r.status, 404, "{}", r.body);
    let r = patch("tok-aadmin", id("bug"), json!({"color": "#111111"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // a rename onto a name another project uses is allowed (per-project names, PJ8a)
    let r = patch("tok-padmin", id("bug"), json!({"name": "Docs"})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    // merge: a different project's target is refused, and a same-project merge works
    let merge = |token: &str, from: Uuid, to: Uuid| {
        let (api, token) = (&api, token.to_owned());
        async move {
            api.call(
                &token,
                "POST",
                "/api/v1/tasks/labels/{id}:merge",
                &format!("{LABELS}/{from}:merge"),
                &[],
                Some(json!({"target_id": to})),
            )
            .await
        }
    };
    let r = merge("tok-padmin", id("bug"), id("docs")).await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(
        r.body["errors"][0]["code"],
        "tasks.label_merge_other_project"
    );
    let r = merge("tok-aadmin", id("defect"), id("bug")).await;
    assert_eq!(r.status, 204, "{}", r.body);
}

#[tokio::test]
async fn types_list_per_project_and_every_project_has_its_own_copy_of_the_seed() {
    let api = Api::new().await;
    let types = |token: &str, project: Option<&str>| {
        let uri = match project {
            Some(p) => format!("{TYPES}?project={p}"),
            None => TYPES.to_owned(),
        };
        let (api, token) = (&api, token.to_owned());
        async move { api.call(&token, "GET", TYPES, &uri, &[], None).await }
    };
    let keys = |r: &Reply| -> Vec<String> {
        assert_eq!(r.status, 200, "{}", r.body);
        r.body
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["key"].as_str().unwrap().to_owned())
            .collect()
    };
    // a null project counts as the first project; alpha and beta have no types until first read,
    // which gives each its own copy of the first project's seed (ensure on miss)
    let seed = keys(&types("tok-ann", None).await);
    assert!(seed.contains(&"dev".to_owned()));
    assert_eq!(keys(&types("tok-ann", Some("default")).await), seed);
    assert_eq!(keys(&types("tok-pa", None).await), seed);
    assert_eq!(keys(&types("tok-pb", Some("beta")).await), seed);
    let own: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.task_type WHERE project_id = ANY($1)")
            .bind([api.alpha, api.beta])
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(own, 2 * i64::try_from(seed.len()).unwrap());
    assert_eq!(types("tok-pa", Some("beta")).await.status, 404);
    // a type of alpha shows in alpha, to its members only
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('design','Design','#111111','pen',50,$1)")
        .bind(api.alpha)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    assert!(keys(&types("tok-pa", None).await).contains(&"design".to_owned()));
    assert_eq!(keys(&types("tok-pb", Some("beta")).await), seed);
    let both = keys(&types("tok-pab", Some("all")).await);
    assert!(both.contains(&"design".to_owned()));
    // a project admin edits the types of the projects they reach only
    let patch = |token: &str, key: &str| {
        let (api, token, key) = (&api, token.to_owned(), key.to_owned());
        async move {
            api.call(
                &token,
                "PATCH",
                "/api/v1/tasks/types/{key}",
                &format!("{TYPES}/{key}"),
                &[],
                Some(json!({"color": "#222222"})),
            )
            .await
        }
    };
    assert_eq!(patch("tok-aadmin", "design").await.status, 200);
    // alpha's own `dev` (its copy of the seed) is editable by its admin and no other project's
    assert_eq!(patch("tok-aadmin", "dev").await.status, 200);
    assert_eq!(patch("tok-aadmin", "nope").await.status, 404);
    let colours: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id, color FROM tasks.task_type WHERE key='dev' ORDER BY color",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        colours
            .iter()
            .filter(|(_, c)| c == "#222222")
            .map(|(p, _)| *p)
            .collect::<Vec<_>>(),
        [api.alpha]
    );
    // a key that several projects have asks the administrator over all projects to name one
    assert_eq!(patch("tok-padmin", "dev").await.status, 422);
    assert_eq!(patch("tok-pa", "design").await.status, 403);
}

#[tokio::test]
async fn the_seeded_catalog_rows_are_given_the_first_project() {
    let api = Api::new().await;
    let cx = api.fx.cx(crate::support::admin(1));
    wrapt_tasks::stamp_seed_catalog(&api.fx.deps, &cx)
        .await
        .unwrap();
    let unset: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM tasks.task_type WHERE project_id IS NULL) + (SELECT count(*) FROM tasks.custom_field_def WHERE project_id IS NULL)",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(unset, 0);
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM tasks.task_type WHERE key='dev'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(DEFAULT_PROJECT_ID));
}

/// A type owned by another project is not usable, on create and on a type change.
#[tokio::test]
async fn a_type_of_another_project_is_refused_on_create_and_on_a_type_change() {
    let api = Api::new().await;
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,template_md,project_id) VALUES ('design','Design','#111111','pen',50,'ALPHA TEMPLATE',$1)")
        .bind(api.alpha)
        .execute(api.fx.test.admin())
        .await
        .unwrap();
    // the owner project uses it and gets its template
    let own = api
        .create(
            "tok-pa",
            json!({"title": "Own", "project": "alpha", "type": "design"}),
        )
        .await;
    assert_eq!(own.status, 201, "{}", own.body);
    assert_eq!(own.body["description_md"], "ALPHA TEMPLATE");
    // another project does not see it: create and type change
    let r = api
        .create(
            "tok-pb",
            json!({"title": "Foreign", "project": "beta", "type": "design"}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/type", "{}", r.body);
    let plain = api
        .create("tok-pb", json!({"title": "Plain", "project": "beta"}))
        .await;
    assert_eq!(plain.status, 201, "{}", plain.body);
    let key = plain.body["key"].as_str().unwrap();
    let r = api
        .patch(
            "tok-pb",
            key,
            &[("If-Match", "\"1\"")],
            json!({"type": "design"}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(!r.body.to_string().contains("ALPHA TEMPLATE"));
    // the seed catalog stays usable everywhere
    let r = api
        .patch(
            "tok-pb",
            key,
            &[("If-Match", "\"1\"")],
            json!({"type": "infra"}),
        )
        .await;
    assert!(r.status < 300, "{}", r.body);
}

/// A type list without a project is `422` for a multi-project caller.
#[tokio::test]
async fn a_types_list_without_a_project_needs_one_for_a_multi_project_caller() {
    let api = Api::new().await;
    for token in ["tok-pab", "tok-padmin"] {
        let r = api.call(token, "GET", TYPES, TYPES, &[], None).await;
        assert_eq!((r.status, r.code()), (422, "project.required"), "{token}");
    }
    let all = format!("{TYPES}?project=all");
    assert_eq!(
        api.call("tok-pab", "GET", TYPES, &all, &[], None)
            .await
            .status,
        200
    );
    assert_eq!(
        api.call("tok-pa", "GET", TYPES, TYPES, &[], None)
            .await
            .status,
        200,
        "one project is inferred"
    );
}

/// A workspace administrator's `project=all` leaves out the projects where the
/// module is off; the system principal keeps its bypass.
#[tokio::test]
async fn an_admins_all_catalog_skips_projects_where_tasks_is_off() {
    let api = Api::new().await;
    made(&api, "tok-pa", "alpha", &["bug"]).await;
    made(&api, "tok-pb", "beta", &["docs"]).await;
    assert_eq!(
        names(&labels(&api, "tok-padmin", Some("all")).await),
        ["bug", "docs"]
    );
    assert_eq!(
        names(&labels(&api, "tok-padmin-boff", Some("all")).await),
        ["bug"],
        "beta has Tasks off"
    );
    let r = api
        .call(
            "tok-padmin-boff",
            "GET",
            TYPES,
            &format!("{TYPES}?project=all"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    // naming the disabled project is the existing refusal
    let r = labels(&api, "tok-padmin-boff", Some("beta")).await;
    assert_eq!((r.status, r.code()), (404, "project.module_disabled"));
}

/// A create that names an existing label waits for a merge that holds the label,
/// and then sees it archived instead of attaching the new task to the merged-away label.
#[tokio::test]
async fn a_create_naming_a_label_waits_for_a_concurrent_merge() {
    let api = Api::new().await;
    assert_eq!(made(&api, "tok-pa", "alpha", &["bug"]).await.status, 201);
    // what a merge holds from its first statement on
    let mut merge = api.fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM tasks.label WHERE name='bug' FOR UPDATE")
        .fetch_one(&mut *merge)
        .await
        .unwrap();
    let create = made(&api, "tok-pa", "alpha", &["bug"]);
    let finish = async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        sqlx::query("UPDATE tasks.label SET archived_at=now() WHERE name='bug'")
            .execute(&mut *merge)
            .await
            .unwrap();
        merge.commit().await.unwrap();
    };
    let (reply, ()) = tokio::join!(create, finish);
    assert_eq!(reply.status, 422, "{}", reply.body);
    let attached: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task_label tl JOIN tasks.label l ON l.id=tl.label_id WHERE l.archived_at IS NOT NULL",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(attached, 1, "only the task made before the merge is on it");
}
