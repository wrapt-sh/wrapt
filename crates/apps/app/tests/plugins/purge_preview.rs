//! The purge preview of a plugin (ADR-0126 section 11, plan DR5c part 2): before an admin purges a
//! plugin that requires the Directory, `GET /api/v1/plugins/{id}/purge-preview` says how many
//! people and organizations the purge deletes and how many stay because another plugin still
//! asserts them, with the plugins that keep them. The preview is the purge's own rule read ahead:
//! the real purge deletes and keeps exactly those rows. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use serde_json::{Value, json};
use support::integrations::Api;
use support::{MAYA, TestApp, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_directory_api::DirectoryReads;
use wrapt_plugins_api::{PluginState, PluginsService};

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>, want: u16) -> Value {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    assert_eq!(status, want, "{verb} {uri}: {body}");
    body
}

async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn ids(t: &TestApp, sql: &str) -> Vec<Uuid> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_all(t.test.admin())
        .await
        .unwrap()
}

/// The ids of the people (`person`) or organizations (`organization`) the CRM asserts, by name.
async fn id_named(t: &TestApp, table: &str, column: &str, name: &str) -> Uuid {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM directory.{table} WHERE {column} = $1"
    )))
    .bind(name)
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

/// `plugin` asserts the person or the organization as it asserts what it knows from a signal: the
/// Directory row gets the plugin as another source. Only the CRM may write whole records, so the
/// test admits the plugin to that first.
async fn asserts(t: &TestApp, plugin: &str, schema: &str, people: &[Uuid], orgs: &[Uuid]) {
    let reader = wrapt_directory::DirectoryReader::new(t.test.db().clone());
    let cx = Ctx::system("purge.preview.tests", t.clock.clone());
    let writer = wrapt_app::modules::directory::writer_for(&t.app.platform, plugin);
    sqlx::query("SELECT directory_api_v1._admit('harness_' || $1, true)")
        .bind(schema)
        .execute(t.test.admin())
        .await
        .unwrap();
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_db::Schema::parse(schema).unwrap(), &cx)
        .await
        .unwrap();
    for id in people {
        let person = reader.person(&cx, *id).await.unwrap().unwrap();
        writer.upsert_person(&mut tx, &person.row).await.unwrap();
    }
    for id in orgs {
        let org = reader.organization(&cx, *id).await.unwrap().unwrap();
        writer.upsert_organization(&mut tx, &org.row).await.unwrap();
    }
    tx.commit().await.unwrap();
}

struct World {
    api: Api,
    /// People and organizations only the CRM asserts.
    crm_only: (Vec<Uuid>, Vec<Uuid>),
    /// Asserted by the CRM and Web Analytics only.
    with_web: (Vec<Uuid>, Vec<Uuid>),
    /// Asserted by the CRM and Meetings only.
    with_meetings: (Vec<Uuid>, Vec<Uuid>),
    /// Asserted by the CRM, Web Analytics and Meetings.
    with_both: (Vec<Uuid>, Vec<Uuid>),
}

/// Five people and three organizations of the CRM; Web Analytics and Meetings assert some of them.
async fn world() -> World {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    t.app
        .platform
        .identity
        .grant_data_class(
            &session_cx(t, MAYA, Role::Admin, 60),
            wrapt_identity::GrantTarget::User(MAYA),
            wrapt_core::principal::DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    for (name, domain) in [
        ("Kestrel Robotics", "kestrel.example"),
        ("Larch Works", "larch.example"),
        ("Mallow Press", "mallow.example"),
    ] {
        let company = json!({"name": name, "domains": [domain]});
        ok(&api, "POST", "/api/v1/companies", Some(company), 201).await;
    }
    for (name, email) in [
        ("Mara Example", "mara@solo-one.example"),
        ("Nia Example", "nia@solo-two.example"),
        ("Ola Example", "ola@solo-three.example"),
        ("Pax Example", "pax@solo-four.example"),
        ("Quin Example", "quin@solo-five.example"),
    ] {
        let person = json!({"full_name": name, "emails": [{"email": email, "primary": true}]});
        ok(&api, "POST", "/api/v1/people", Some(person), 201).await;
    }
    let p = |name: &'static str| id_named(t, "person", "display_name", name);
    let o = |name: &'static str| id_named(t, "organization", "name", name);
    let (mara, nia, ola, pax, quin) = (
        p("Mara Example").await,
        p("Nia Example").await,
        p("Ola Example").await,
        p("Pax Example").await,
        p("Quin Example").await,
    );
    let (kestrel, larch, mallow) = (
        o("Kestrel Robotics").await,
        o("Larch Works").await,
        o("Mallow Press").await,
    );
    // Web knows Ola, Pax and Larch; Meetings knows Pax, Quin and Mallow... and Larch too, so that
    // one organization has two keepers.
    asserts(t, "web-analytics", "web", &[ola, pax], &[larch]).await;
    asserts(t, "meetings", "meetings", &[pax, quin], &[larch, mallow]).await;
    World {
        api,
        crm_only: (vec![mara, nia], vec![kestrel]),
        with_web: (vec![ola], vec![]),
        with_meetings: (vec![quin], vec![mallow]),
        with_both: (vec![pax], vec![larch]),
    }
}

async fn preview(api: &Api, plugin: &str) -> (u16, Value) {
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "GET",
            &format!("/api/v1/plugins/{plugin}/purge-preview"),
            None,
        )
        .await;
    (status, body)
}

fn sorted(mut v: Vec<Uuid>) -> Vec<Uuid> {
    v.sort();
    v
}

#[tokio::test]
async fn purge_preview_counts() {
    let w = world().await;
    let t = &w.api.t;
    let (status, body) = preview(&w.api, "crm").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["plugin"], "crm");
    let d = &body["directory"];
    assert_eq!(d["people_deleted"], 2, "{body}");
    assert_eq!(d["organizations_deleted"], 1, "{body}");
    assert_eq!(d["people_kept"], 3, "{body}");
    assert_eq!(d["organizations_kept"], 2, "{body}");
    // Each kept entity counts under every other plugin that asserts it, so the lists add up to
    // more than the kept totals.
    assert_eq!(
        d["kept_by"],
        json!([
            {"plugin": "meetings", "name": "Meetings", "people": 2, "organizations": 2},
            {"plugin": "web-analytics", "name": "Web Analytics", "people": 2, "organizations": 1},
        ]),
        "{body}"
    );
    // The preview changes nothing.
    assert_eq!(
        ids(t, "SELECT id FROM directory.person").await.len(),
        5,
        "a preview deletes nothing"
    );

    // The real purge deletes and keeps exactly what the preview said.
    force_state(t, "crm", PluginState::Maintenance).await;
    t.app
        .platform
        .plugins
        .purge(&admin(t), "crm", "crm")
        .await
        .unwrap();
    let people_left = sorted(ids(t, "SELECT id FROM directory.person").await);
    let orgs_left = sorted(ids(t, "SELECT id FROM directory.organization").await);
    let mut kept_people = [
        w.with_web.0.clone(),
        w.with_meetings.0.clone(),
        w.with_both.0.clone(),
    ]
    .concat();
    let mut kept_orgs = [
        w.with_web.1.clone(),
        w.with_meetings.1.clone(),
        w.with_both.1.clone(),
    ]
    .concat();
    kept_people.sort();
    kept_orgs.sort();
    assert_eq!(
        people_left, kept_people,
        "the kept people are the shared ones"
    );
    assert_eq!(
        orgs_left, kept_orgs,
        "the kept organizations are the shared ones"
    );
    for gone in w.crm_only.0.iter().chain(&w.crm_only.1) {
        let n: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM directory.person WHERE id = $1) \
                  + (SELECT count(*) FROM directory.organization WHERE id = $1)",
        )
        .bind(gone)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(n, 0, "{gone} was CRM-only and is deleted");
    }
    // And the kept ones are the ones listed under the other plugins.
    let reader = wrapt_directory::DirectoryReader::new(t.test.db().clone());
    let cx = Ctx::system("purge.preview.tests", t.clock.clone());
    let meetings = reader
        .sourced_among(
            &cx,
            "meetings",
            &[kept_people.clone(), kept_orgs.clone()].concat(),
        )
        .await
        .unwrap();
    let expected: Vec<Uuid> = [
        w.with_meetings.0.clone(),
        w.with_both.0.clone(),
        w.with_meetings.1.clone(),
        w.with_both.1.clone(),
    ]
    .concat();
    assert_eq!(sorted(meetings), sorted(expected));
    // A second preview, after the purge, has nothing left to delete.
    let (status, body) = preview(&w.api, "crm").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["directory"]["people_deleted"], 0);
    assert_eq!(body["directory"]["people_kept"], 0);
}

#[tokio::test]
async fn purge_preview_null_without_directory() {
    let w = world().await;
    // A plugin that does not require the Directory, and the Directory itself.
    for plugin in ["notes", "directory"] {
        let (status, body) = preview(&w.api, plugin).await;
        assert_eq!(status, 200, "{plugin}: {body}");
        assert_eq!(body, json!({"plugin": plugin, "directory": null}));
    }
    let (status, _) = preview(&w.api, "no-such-plugin").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn purge_preview_admin_only() {
    let w = world().await;
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.tom),
            "GET",
            "/api/v1/plugins/crm/purge-preview",
            None,
        )
        .await;
    assert_eq!(status, 403, "{body}");
    let (status, _, _) = w
        .api
        .call(None, "GET", "/api/v1/plugins/crm/purge-preview", None)
        .await;
    assert_eq!(status, 401);
}
