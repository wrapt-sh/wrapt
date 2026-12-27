//! PJ8c (drop and types seed, ADR-0112): task type keys per project. `alpha` and `beta` each get
//! their own `dev` type, `kind` field definition and mapping, reusing the same type and field keys
//! (the global keys are gone since release 2). Everything below runs through the real service and
//! routes. `tok-pa`/`tok-pb`/`tok-pab` are members of alpha, beta and both; `tok-aadmin`
//! administers alpha; `tok-padmin` administers all projects.

use crate::support::http::{Api, Reply};
use serde_json::{Value, json};
use uuid::Uuid;

const TYPES: &str = "/api/v1/tasks/types";
const TYPE: &str = "/api/v1/tasks/types/{key}";
const MOVE: &str = "/api/v1/tasks/{key}:moveToProject";

/// The project's own `dev` type, its own `kind` definition (own choices) and the mapping.
async fn seed_dev(api: &Api, project: Uuid, template: &str, label: &str, choices: &[&str]) {
    let pool = api.fx.test.admin();
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,template_md,project_id) VALUES ('dev',$1,'#111111','code',0,$2,$3)")
        .bind(label).bind(template).bind(project).execute(pool).await.unwrap();
    // a second type, so a type change has somewhere to go: the project's own copy of `infra`
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,template_md,position,project_id) SELECT key,label,color,icon,template_md,position,$1 FROM tasks.task_type WHERE key='infra' AND project_id=$2")
        .bind(project).bind(wrapt_projects_api::DEFAULT_PROJECT_ID).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tasks.custom_field_def (id,entity_type,key,label,type,options,required,position,project_id) VALUES ($1,'task','kind',$2,'select',$3,false,0,$4)")
        .bind(Uuid::now_v7()).bind(format!("Kind of {label}")).bind(json!({"choices": choices})).bind(project).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO tasks.type_field (type_key,field_key,position,rule,project_id) VALUES ('dev','kind',0,'{}',$1)")
        .bind(project).execute(pool).await.unwrap();
}

async fn world() -> Api {
    let api = Api::new().await;
    seed_dev(
        &api,
        api.alpha,
        "ALPHA TEMPLATE",
        "Alpha dev",
        &["feature", "bug", "incident"],
    )
    .await;
    seed_dev(
        &api,
        api.beta,
        "BETA TEMPLATE",
        "Beta dev",
        &["incident", "ops"],
    )
    .await;
    api
}

async fn types(api: &Api, token: &str, project: &str) -> Reply {
    api.call(
        token,
        "GET",
        TYPES,
        &format!("{TYPES}?project={project}"),
        &[],
        None,
    )
    .await
}

fn dev_of(r: &Reply) -> Vec<Value> {
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["key"] == "dev")
        .cloned()
        .collect()
}

async fn patch_type(
    api: &Api,
    token: &str,
    key: &str,
    project: Option<&str>,
    body: Value,
) -> Reply {
    let uri = match project {
        Some(p) => format!("{TYPES}/{key}?project={p}"),
        None => format!("{TYPES}/{key}"),
    };
    api.call(token, "PATCH", TYPE, &uri, &[], Some(body)).await
}

async fn made(api: &Api, token: &str, body: Value) -> Reply {
    api.create(token, body).await
}

async fn made_ok(api: &Api, token: &str, body: Value) -> String {
    let r = made(api, token, body).await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["key"].as_str().unwrap().to_owned()
}

async fn mv(api: &Api, token: &str, key: &str, project: &str) -> Reply {
    api.call(
        token,
        "POST",
        MOVE,
        &format!("/api/v1/tasks/{key}:moveToProject"),
        &[],
        Some(json!({"project": project})),
    )
    .await
}

async fn project_of(api: &Api, key: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE number=$1")
        .bind(key.trim_start_matches("T-").parse::<i64>().unwrap())
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn types_list_returns_each_projects_own_dev_with_its_own_fields() {
    let api = world().await;
    for (token, project, label, choices) in [
        (
            "tok-pa",
            "alpha",
            "Alpha dev",
            json!(["feature", "bug", "incident"]),
        ),
        ("tok-pb", "beta", "Beta dev", json!(["incident", "ops"])),
    ] {
        let devs = dev_of(&types(&api, token, project).await);
        assert_eq!(devs.len(), 1, "{project}: {devs:?}");
        assert_eq!(devs[0]["label"], label);
        let fields = devs[0]["fields"].as_array().unwrap();
        assert_eq!(
            fields.len(),
            1,
            "{project}: only its own mapping: {fields:?}"
        );
        assert_eq!(fields[0]["key"], "kind");
        assert_eq!(fields[0]["options"]["choices"], choices);
    }
    // `all` lists both, each with its own fields
    let all = dev_of(&types(&api, "tok-pab", "all").await);
    let mut labels: Vec<&str> = all.iter().map(|t| t["label"].as_str().unwrap()).collect();
    labels.sort();
    assert_eq!(labels, ["Alpha dev", "Beta dev"]);
}

#[tokio::test]
async fn create_takes_the_projects_template_and_validates_against_its_definitions() {
    let api = world().await;
    let a = made(
        &api,
        "tok-pa",
        json!({"title": "A", "project": "alpha", "type": "dev", "custom": {"kind": "bug"}}),
    )
    .await;
    assert_eq!(a.status, 201, "{}", a.body);
    assert_eq!(a.body["description_md"], "ALPHA TEMPLATE");
    let b = made(
        &api,
        "tok-pb",
        json!({"title": "B", "project": "beta", "type": "dev", "custom": {"kind": "ops"}}),
    )
    .await;
    assert_eq!(b.status, 201, "{}", b.body);
    assert_eq!(b.body["description_md"], "BETA TEMPLATE");
    // each project refuses the other's choices
    for (token, project, kind) in [("tok-pa", "alpha", "ops"), ("tok-pb", "beta", "bug")] {
        let r = made(
            &api,
            token,
            json!({"title": "X", "project": project, "type": "dev", "custom": {"kind": kind}}),
        )
        .await;
        assert_eq!(r.status, 422, "{project} {kind}: {}", r.body);
    }
}

#[tokio::test]
async fn a_type_change_in_beta_uses_betas_template_and_fields() {
    let api = world().await;
    // the old template is the project's own: beta's dev template swaps for infra's
    let dev = made_ok(
        &api,
        "tok-pb",
        json!({"title": "Dev", "project": "beta", "type": "dev"}),
    )
    .await;
    let r = api
        .patch(
            "tok-pb",
            &dev,
            &[("If-Match", "\"1\"")],
            json!({"type": "infra"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert!(
        r.body["description_md"]
            .as_str()
            .unwrap()
            .starts_with("## Change"),
        "{}",
        r.body
    );
    // the new template and fields are the project's own
    let infra = made_ok(
        &api,
        "tok-pb",
        json!({"title": "Infra", "project": "beta", "type": "infra"}),
    )
    .await;
    let r = api
        .patch(
            "tok-pb",
            &infra,
            &[("If-Match", "\"1\"")],
            json!({"type": "dev", "custom": {"kind": "incident"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["description_md"], "BETA TEMPLATE");
    assert_eq!(r.body["custom"]["kind"], "incident");
    let version = r.body["version"].to_string();
    let r = api
        .patch(
            "tok-pb",
            &infra,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"custom": {"kind": "bug"}}),
        )
        .await;
    assert_eq!(r.status, 422, "bug is alpha's choice: {}", r.body);
}

#[tokio::test]
async fn type_update_names_a_project_and_never_touches_another() {
    let api = world().await;
    let label = |r: &Reply| r.body["label"].as_str().unwrap().to_owned();
    // an administrator of everything names the project
    let r = patch_type(
        &api,
        "tok-padmin",
        "dev",
        Some("beta"),
        json!({"label": "Beta renamed"}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(label(&r), "Beta renamed");
    assert_eq!(r.body["fields"].as_array().unwrap().len(), 1);
    assert_eq!(
        dev_of(&types(&api, "tok-pa", "alpha").await)[0]["label"],
        "Alpha dev"
    );
    assert_eq!(
        dev_of(&types(&api, "tok-pb", "beta").await)[0]["label"],
        "Beta renamed"
    );
    // without a project, an administrator of alpha only changes alpha's
    let r = patch_type(
        &api,
        "tok-aadmin",
        "dev",
        None,
        json!({"label": "Alpha renamed"}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(label(&r), "Alpha renamed");
    assert_eq!(
        dev_of(&types(&api, "tok-pb", "beta").await)[0]["label"],
        "Beta renamed"
    );
    // beta is out of reach of that administrator
    let r = patch_type(
        &api,
        "tok-aadmin",
        "dev",
        Some("beta"),
        json!({"label": "x"}),
    )
    .await;
    assert_eq!(r.status, 404, "{}", r.body);
    // a key in no project, and a key that exists only in another project, are 404
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('design','Design','#111111','pen',50,$1)")
        .bind(api.beta).execute(api.fx.test.admin()).await.unwrap();
    for (token, key, project) in [
        ("tok-aadmin", "nope", None),
        ("tok-aadmin", "design", None),
        ("tok-padmin", "design", Some("alpha")),
        ("tok-padmin", "nope", Some("beta")),
    ] {
        let r = patch_type(&api, token, key, project, json!({"label": "x"})).await;
        assert_eq!(r.status, 404, "{key} {project:?}: {}", r.body);
    }
    // an all-projects administrator with no project and a key in several projects is asked to name one
    let r = patch_type(&api, "tok-padmin", "dev", None, json!({"label": "x"})).await;
    assert_eq!(
        (r.status, r.code()),
        (422, "project.required"),
        "{}",
        r.body
    );
    // an unambiguous key still works without a project
    let r = patch_type(
        &api,
        "tok-padmin",
        "design",
        None,
        json!({"color": "#222222"}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
}

#[tokio::test]
async fn a_move_resolves_dev_in_the_target_and_refuses_the_whole_subtree_on_an_invalid_value() {
    let api = world().await;
    let root = made_ok(
        &api,
        "tok-pab",
        json!({"title": "Root", "project": "alpha", "type": "dev", "custom": {"kind": "incident"}}),
    )
    .await;
    let child = made_ok(
        &api,
        "tok-pab",
        json!({"title": "Child", "project": "alpha", "type": "dev", "parent": root, "custom": {"kind": "bug"}}),
    )
    .await;
    // `bug` is not a choice of beta's `kind`: nothing moves
    let r = mv(&api, "tok-pab", &root, "beta").await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.body["errors"][0]["code"], "tasks.move_custom_invalid");
    assert!(
        r.body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains(&child)
    );
    for key in [&root, &child] {
        assert_eq!(project_of(&api, key).await, Some(api.alpha), "{key} stays");
    }
    let moved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type='tasks.task.updated'")
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(moved, 0, "no event for a refused move");
    // once the value fits beta's definition the subtree moves and resolves beta's dev
    let version = api.get("tok-pab", &child).await.body["version"].to_string();
    let r = api
        .patch(
            "tok-pab",
            &child,
            &[("If-Match", &format!("\"{version}\""))],
            json!({"custom": {"kind": "incident"}}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let r = mv(&api, "tok-pab", &root, "beta").await;
    assert_eq!(r.status, 200, "{}", r.body);
    for key in [&root, &child] {
        assert_eq!(project_of(&api, key).await, Some(api.beta));
    }
    // a type that beta does not have is still the catalog mismatch
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,project_id) VALUES ('design','Design','#111111','pen',50,$1)")
        .bind(api.alpha).execute(api.fx.test.admin()).await.unwrap();
    let design = made_ok(
        &api,
        "tok-pab",
        json!({"title": "Design", "project": "alpha", "type": "design"}),
    )
    .await;
    let r = mv(&api, "tok-pab", &design, "beta").await;
    assert_eq!(
        r.body["errors"][0]["code"], "tasks.move_catalog_mismatch",
        "{}",
        r.body
    );
}

#[tokio::test]
async fn the_type_filter_with_a_project_returns_that_projects_tasks_only() {
    let api = world().await;
    let a = made_ok(
        &api,
        "tok-pab",
        json!({"title": "A", "project": "alpha", "type": "dev"}),
    )
    .await;
    let b = made_ok(
        &api,
        "tok-pab",
        json!({"title": "B", "project": "beta", "type": "dev"}),
    )
    .await;
    let keys = |r: Reply| -> Vec<String> {
        assert_eq!(r.status, 200, "{}", r.body);
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["key"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        keys(api.list("tok-pab", "q=type%3Adev&project=alpha").await),
        [a]
    );
    assert_eq!(
        keys(api.list("tok-pab", "q=type%3Adev&project=beta").await),
        [b]
    );
}

#[tokio::test]
async fn one_service_instance_sees_a_project_seeded_after_it_was_warmed() {
    let api = Api::new().await;
    seed_dev(
        &api,
        api.alpha,
        "ALPHA TEMPLATE",
        "Alpha dev",
        &["feature", "bug"],
    )
    .await;
    // warm the instance on alpha: types and a create read the field sets
    assert_eq!(dev_of(&types(&api, "tok-pa", "alpha").await).len(), 1);
    assert_eq!(
        made(
            &api,
            "tok-pa",
            json!({"title": "A", "project": "alpha", "type": "dev", "custom": {"kind": "bug"}})
        )
        .await
        .status,
        201
    );
    // beta is seeded while the same instance runs
    seed_dev(
        &api,
        api.beta,
        "BETA TEMPLATE",
        "Beta dev",
        &["incident", "ops"],
    )
    .await;
    let devs = dev_of(&types(&api, "tok-pb", "beta").await);
    assert_eq!(
        devs[0]["fields"][0]["options"]["choices"],
        json!(["incident", "ops"])
    );
    let r = made(
        &api,
        "tok-pb",
        json!({"title": "B", "project": "beta", "type": "dev", "custom": {"kind": "ops"}}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["description_md"], "BETA TEMPLATE");
}

/// The `project=all` list names each type's project, so the same key
/// from several projects is told apart (own template, own fields).
#[tokio::test]
async fn the_all_projects_list_names_the_project_of_each_type() {
    let api = world().await;
    let r = types(&api, "tok-padmin", "all").await;
    let devs = dev_of(&r);
    let mut slugs: Vec<(String, String)> = devs
        .iter()
        .map(|t| {
            (
                t["project"]["slug"].as_str().unwrap().to_owned(),
                t["template_md"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    slugs.sort();
    assert!(
        slugs.contains(&("alpha".into(), "ALPHA TEMPLATE".into())),
        "{slugs:?}"
    );
    assert!(
        slugs.contains(&("beta".into(), "BETA TEMPLATE".into())),
        "{slugs:?}"
    );
    assert!(slugs.iter().any(|(slug, _)| slug == "default"), "{slugs:?}");
    for t in &devs {
        let own = match t["project"]["slug"].as_str().unwrap() {
            "alpha" => Some(("Kind of Alpha dev", 3)),
            "beta" => Some(("Kind of Beta dev", 2)),
            _ => None,
        };
        if let Some((label, choices)) = own {
            assert_eq!(t["fields"][0]["label"], label);
            assert_eq!(
                t["fields"][0]["options"]["choices"]
                    .as_array()
                    .unwrap()
                    .len(),
                choices
            );
        }
    }
}

/// The first edit of a project's catalog seeds it (no event, no
/// earlier use) and changes that project's own row only.
#[tokio::test]
async fn the_first_type_update_of_an_unseeded_project_seeds_it_and_leaves_the_default_alone() {
    let api = Api::new().await;
    let before: Option<String> =
        sqlx::query_scalar("SELECT color FROM tasks.task_type WHERE key='infra' AND project_id=$1")
            .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
            .fetch_optional(api.fx.test.admin())
            .await
            .unwrap();
    let r = patch_type(
        &api,
        "tok-padmin",
        "infra",
        Some("beta"),
        json!({"color": "#123456"}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["color"], "#123456");
    assert_eq!(r.body["project"]["slug"], "beta");
    let colours: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT project_id, color FROM tasks.task_type WHERE key='infra' ORDER BY project_id",
    )
    .fetch_all(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(colours.len(), 2, "{colours:?}");
    assert!(colours.contains(&(api.beta, "#123456".into())));
    assert!(colours.contains(&(wrapt_projects_api::DEFAULT_PROJECT_ID, before.unwrap())));
}
