//! What Analytics adds to people and accounts (ADR-0126 section 7): the product user of a person
//! the Directory already holds, by email address, and the product account it holds under the same
//! key. Nobody is created. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::json;
use uuid::Uuid;
use wrapt_app::BuildError;
use wrapt_directory::DriftMode;
use wrapt_plugins_api::{PluginState, PurgeCtx};
use wrapt_privacy_api::{
    Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::merge_plugins::run_jobs;
use crate::support;

const USER: &str = "analytics.user";
const ACCOUNT: &str = "analytics.account";
const LONG_AGO: &str = "2023-01-01T00:00:00Z";

/// Runs the job as its schedule does.
async fn sweep(w: &W) {
    let mut tx = wrapt_db::Tx::begin(w.t.test.db(), wrapt_analytics::SCHEMA, &w.cx)
        .await
        .unwrap();
    w.t.app
        .platform
        .late_jobs
        .get()
        .unwrap()
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("analytics.directory_identifiers", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run_jobs(w).await;
}

/// A product user; `email:` ids are visitors known only by an address.
async fn user(w: &W, namespace: &str, user_id: &str, email: Option<&str>) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO analytics.person (person_id, namespace, user_id, email, first_seen, \
           last_seen_at, seq, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, now(), now(), nextval('analytics.identity_seq'), now(), now())",
    )
    .bind(id)
    .bind(namespace)
    .bind(user_id)
    .bind(email)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn account(w: &W, namespace: &str, account_id: &str) {
    sqlx::query(
        "INSERT INTO analytics.account (namespace, account_id, seq, created_at, updated_at) \
         VALUES ($1, $2, nextval('analytics.identity_seq'), now(), now())",
    )
    .bind(namespace)
    .bind(account_id)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

async fn property(w: &W, slug: &str, namespace: &str, project: Uuid) {
    sqlx::query(
        "INSERT INTO analytics.property (slug, name, kind, namespace, created_at, updated_at, \
           project_id) VALUES ($1, $1, 'app', $2, now(), now(), $3)",
    )
    .bind(slug)
    .bind(namespace)
    .bind(project)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

/// The current values of `kind`: `(value, record, method, data class)`.
async fn held(w: &W, kind: &str) -> Vec<(String, Uuid, String, Option<String>)> {
    sqlx::query_as(
        "SELECT i.value_norm, i.entity_id, a.method, a.data_class FROM directory.identifier i \
         JOIN directory.identifier_assertion a ON a.identifier_id = i.id AND a.valid_to IS NULL \
         WHERE i.kind = $1 AND a.source_plugin = 'analytics' AND i.valid_to IS NULL ORDER BY 1",
    )
    .bind(kind)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn on(value: &str, person: Uuid) -> (String, Uuid, String, Option<String>) {
    (
        value.to_owned(),
        person,
        "email_exact".to_owned(),
        Some("analytics.pii".to_owned()),
    )
}

/// Every record of the Directory, dead or alive.
async fn records(w: &W) -> i64 {
    w.count(
        "SELECT (SELECT count(*) FROM directory.person) + (SELECT count(*) FROM \
         directory.organization) + (SELECT count(*) FROM directory.account)",
    )
    .await
}

/// `C-1` with the product account `toucan:ws_1`; the account's record.
async fn linked_account(w: &W) -> Uuid {
    let (key, _) = w.company("Kestrel Robotics", "kestrel.example").await;
    let body = serde_json::from_value(json!({"account_ref": "toucan:ws_1"})).unwrap();
    w.crm.link_account(&w.admin, &key, body).await.unwrap();
    sqlx::query_scalar("SELECT id FROM directory.account WHERE external_key = 'toucan:ws_1'")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn analytics_user_asserted_only_for_known_persons() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, bea) = w.person("Bea Example", "bea@known.example").await;
    let workspace = linked_account(&w).await;
    property(&w, "toucan-app", "toucan", DEFAULT_PROJECT_ID).await;
    user(&w, "toucan", "u_1", Some("ada@known.example")).await;
    user(&w, "finch", "77", Some("ada@known.example")).await;
    // Nobody the Directory holds, nobody with an address, and a visitor who is not a user.
    user(&w, "toucan", "u_2", Some("stranger@nowhere.example")).await;
    user(&w, "toucan", "u_3", None).await;
    user(&w, "toucan", "email:abcd", Some("bea@known.example")).await;
    account(&w, "toucan", "ws_1").await;
    account(&w, "toucan", "ws_2").await;
    let before = records(&w).await;

    sweep(&w).await;
    assert_eq!(
        held(&w, USER).await,
        [on("finch:77", ada), on("toucan:u_1", ada)]
    );
    assert_eq!(
        held(&w, ACCOUNT).await,
        [(
            "toucan:ws_1".to_owned(),
            workspace,
            "plugin".to_owned(),
            None
        )]
    );
    assert_eq!(records(&w).await, before, "nobody is created");
    let drift = wrapt_app::modules::directory::drift_checker(&w.t.app.platform);
    let found = drift.check(&w.cx, DriftMode::Full).await.unwrap();
    assert_eq!(found.drift, 0, "the CRM's copy is not measured by it");

    // Again: nothing changes, nothing is announced.
    let asserted = w.events("directory.identifier.asserted").await;
    sweep(&w).await;
    assert_eq!(w.events("directory.identifier.asserted").await, asserted);

    // The user changes the address to another person's, the other one merges into a third.
    let keeper = user(&w, "finch", "78", None).await;
    for (sql, id) in [
        (
            "UPDATE analytics.person SET email = 'bea@known.example' \
             WHERE user_id = 'u_1' AND person_id <> $1",
            keeper,
        ),
        (
            "UPDATE analytics.person SET merged_into = $1 WHERE user_id = '77'",
            keeper,
        ),
    ] {
        sqlx::query(sql)
            .bind(id)
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    sweep(&w).await;
    assert_eq!(held(&w, USER).await, [on("toucan:u_1", bea)]);
    assert_eq!(records(&w).await, before);
}

/// With projects kept apart, the users of one project's product say nothing about the people of
/// another project.
#[tokio::test]
async fn a_user_is_asserted_in_the_projects_of_its_product() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let elsewhere = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'other', 'Other')")
        .bind(elsewhere)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    property(&w, "toucan-app", "toucan", DEFAULT_PROJECT_ID).await;
    property(&w, "finch-app", "finch", elsewhere).await;
    user(&w, "toucan", "u_1", Some("ada@known.example")).await;
    user(&w, "finch", "77", Some("ada@known.example")).await;
    sweep(&w).await;
    assert_eq!(
        held(&w, USER).await,
        [on("finch:77", ada), on("toucan:u_1", ada)]
    );

    let platform = &w.t.app.platform;
    platform
        .settings
        .write_guarded(
            &w.cx,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    sweep(&w).await;
    assert_eq!(held(&w, USER).await, [on("toucan:u_1", ada)]);
}

/// The end of what Analytics knows is the end of what it asserts, history included: its retention,
/// an erasure and its purge. The people stay, the CRM holds them.
#[tokio::test]
async fn what_analytics_forgets_leaves_the_directory() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let (_, bea) = w.person("Bea Example", "bea@known.example").await;
    let (_, cy) = w.person("Cy Example", "cy@known.example").await;
    linked_account(&w).await;
    let old = user(&w, "toucan", "u_old", Some("ada@known.example")).await;
    user(&w, "toucan", "u_bea", Some("bea@known.example")).await;
    user(&w, "toucan", "u_cy", Some("cy@known.example")).await;
    account(&w, "toucan", "ws_1").await;
    sweep(&w).await;
    assert_eq!(
        held(&w, USER).await,
        [
            on("toucan:u_bea", bea),
            on("toucan:u_cy", cy),
            on("toucan:u_old", ada)
        ]
    );
    let all = async || {
        w.count("SELECT count(*) FROM directory.identifier WHERE kind LIKE 'analytics.%'")
            .await
    };
    assert_eq!(all().await, 4);

    // Its retention.
    sqlx::query(
        "UPDATE analytics.person SET first_seen = $2::timestamptz, last_seen_at = $2::timestamptz \
         WHERE person_id = $1",
    )
    .bind(old)
    .bind(LONG_AGO)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE analytics.account SET updated_at = $1::timestamptz")
        .bind(LONG_AGO)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let handler = wrapt_app::modules::analytics::privacy(&w.t.app.platform);
    let privacy = PrivacyCtx {
        ctx: w.cx.clone(),
        holds: LegalHolds::empty(),
        request: None,
    };
    let cutoffs = Cutoffs {
        now: w.cx.now(),
        before: [(
            "analytics.identities".to_owned(),
            "2024-01-01T00:00:00Z".parse().unwrap(),
        )]
        .into(),
        holds: LegalHolds::empty(),
    };
    handler.expire(&privacy, &cutoffs).await.unwrap();
    assert_eq!(held(&w, ACCOUNT).await, []);
    assert_eq!(
        held(&w, USER).await,
        [on("toucan:u_bea", bea), on("toucan:u_cy", cy)]
    );

    // An erasure of a product user.
    let subject = SubjectIdentifiers {
        emails: vec!["bea@known.example".to_owned()],
        ..SubjectIdentifiers::new(SubjectKind::ExternalPerson)
    };
    handler
        .erase(&privacy, &subject, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(held(&w, USER).await, [on("toucan:u_cy", cy)]);
    assert_eq!(all().await, 1, "their history went too");

    // The purge.
    force_state(&w.t, "analytics", PluginState::Maintenance).await;
    let purge = w.t.app.platform.plugin_purges.get("analytics").unwrap();
    purge
        .purge(PurgeCtx {
            plugin: "analytics",
            cx: &w.admin,
        })
        .await
        .unwrap();
    assert_eq!(all().await, 0);
    let sources: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT array_to_string(sources, ',') FROM directory.person ORDER BY 1",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(sources, ["crm"]);
}

/// Analytics only names the Directory as optional, and writes through the handle that edge gives
/// it. A plugin that names no such dependency and asks for the handle stops the app from
/// starting: the mistake cannot surface later as lost data.
#[tokio::test]
async fn optional_writer_delegation() {
    let w = world().await;
    let (_, ada) = w.person("Ada Example", "ada@known.example").await;
    let write = async |plugin: &str, schema: wrapt_db::Schema, kind: &str| {
        let handle = wrapt_app::modules::directory::writer_for(&w.t.app.platform, plugin);
        let mut tx = wrapt_db::Tx::begin(w.t.test.db(), schema, &w.cx)
            .await
            .unwrap();
        let item = wrapt_directory_api::PlaceIdentifier {
            kind: kind.to_owned(),
            value: "toucan:u_1".to_owned(),
            from: None,
            to: Some(ada),
            method: wrapt_directory_api::AssertionMethod::EmailExact,
            confidence: None,
        };
        let out = handle.place_identifiers(&mut tx, &[item]).await;
        if out.is_ok() {
            tx.commit().await.unwrap();
        }
        out
    };
    assert_eq!(
        write("analytics", wrapt_analytics::SCHEMA, USER).await,
        Ok(1)
    );
    assert_eq!(held(&w, USER).await, [on("toucan:u_1", ada)]);
    // Boards has nothing to do with the Directory.
    assert_eq!(
        write("boards", wrapt_db::Schema::parse("boards").unwrap(), USER).await,
        Err(wrapt_directory_api::DirectoryError::Unavailable)
    );

    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let error = wrapt_app::build_with(
        support::config(&test, &[]),
        wrapt_app::ProcessRole::Worker,
        wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            extra: vec![Box::new(|app: &mut wrapt_app::AppBuilder| {
                app.on_platform(|p| {
                    let _ = wrapt_app::modules::directory::writer_for(p, "boards");
                });
            })],
            ..Default::default()
        },
    )
    .await
    .err()
    .expect("the app does not start");
    let text = error.to_string();
    assert!(matches!(error, BuildError::Registration { .. }), "{text}");
    assert!(
        text.contains("`boards`") && text.contains("`directory`"),
        "{text}"
    );
}
