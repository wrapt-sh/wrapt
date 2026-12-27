//! What a Directory merge records for undo, the field choices, the merge and erasure lock and the
//! archived-project refusal (ADR-0126 section 8, plan DR5c part 2). Needs
//! `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::ProjectSet;
use wrapt_directory_api::{DirectoryError, MergeChoices, MergeSide};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

use crate::merge::{W, world};

async fn record(w: &W, id: Uuid) -> (Value, Value) {
    sqlx::query_as::<_, (Value, Value)>(
        "SELECT moved, snapshot FROM directory.merge_record WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

fn ids(v: &Value, key: &str) -> Vec<Uuid> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|e| e[key].as_str().unwrap().parse().unwrap())
        .collect()
}

/// A merge writes format 2 and everything undo needs: the graph trail and the row maps. The
/// maps point at real rows, and no email or name is in `moved`.
#[tokio::test]
async fn merge_records_a_graph_trail_and_row_maps() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@record.example").await;
    let loser = w.web_person("web-analytics", "wes@record.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let (moved, _) = record(&w, done.merge_record).await;
    assert_eq!(moved["format"], 2);
    // Existing keys stay.
    for key in [
        "identifiers",
        "relations",
        "identifier_assertions",
        "assertions",
    ] {
        assert!(moved.get(key).is_some(), "{key}");
    }
    // The trail names the merged alias the graph inserted.
    assert!(moved["graph"]["merged_alias"].is_string(), "{moved}");
    assert!(moved["graph"]["moved_aliases"].is_array());
    assert!(moved["graph"]["repointed"].is_array());

    let map = &moved["identifier_map"];
    assert_eq!(map.as_array().unwrap().len(), 1);
    for (from, to) in ids(map, "from").into_iter().zip(ids(map, "to")) {
        let closed: bool = sqlx::query_scalar(
            "SELECT valid_to IS NOT NULL AND entity_id = $2 FROM directory.identifier WHERE id = $1",
        )
        .bind(from)
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        let opened: bool = sqlx::query_scalar(
            "SELECT valid_to IS NULL AND entity_id = $2 FROM directory.identifier WHERE id = $1",
        )
        .bind(to)
        .bind(survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert!(closed && opened);
    }
    let assertions = moved["assertion_map"].as_array().unwrap();
    assert!(!assertions.is_empty());
    for a in assertions {
        let table = a["table"].as_str().unwrap();
        assert!(["identifier_assertion", "relation_assertion"].contains(&table));
        let closed: Uuid = a["closed"].as_str().unwrap().parse().unwrap();
        let n = w
            .count(&format!(
                "SELECT count(*) FROM directory.{table} WHERE id = '{closed}' AND valid_to IS NOT NULL"
            ))
            .await;
        assert_eq!(n, 1);
        if let Some(opened) = a["opened"].as_str() {
            let n = w
                .count(&format!(
                    "SELECT count(*) FROM directory.{table} WHERE id = '{opened}' AND valid_to IS NULL"
                ))
                .await;
            assert_eq!(n, 1);
        }
    }
    assert!(moved["relation_map"].is_array());
    assert!(moved["primary_demoted"].is_array());
    let versions = &moved["versions"];
    assert!(versions["from_after"].as_i64().unwrap() > 0);
    assert!(versions["into_after"].as_i64().unwrap() > 0);
    assert!(moved["into_sources_before"].is_array());

    // The graph trail keeps the loser's title (`loser_title`, which undo restores); it is the one
    // value in `moved`, and an erasure empties `moved` (see the erasure test).
    let mut without_title = moved.clone();
    without_title["graph"]["loser_title"] = json!("");
    let text = without_title.to_string();
    for value in ["sam@record.example", "wes@record.example", "Sam", "Wes"] {
        assert!(!text.contains(value), "{value} is in moved: {text}");
    }
}

async fn display_name(w: &W, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT display_name FROM directory.person WHERE id = $1")
        .bind(id)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

async fn emails(w: &W, id: Uuid) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT value_norm, is_primary FROM directory.identifier WHERE entity_id = $1 \
         AND kind = 'email' AND valid_to IS NULL ORDER BY value_norm",
    )
    .bind(id)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

/// The name and primary-email choices of a person merge: `From` takes the loser's value, and the
/// email not chosen stays as another identifier. The record keeps the sides, not values.
#[tokio::test]
async fn merge_applies_name_and_primary_email_choices() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@choice.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@choice.example").await;
    let choices = MergeChoices {
        display_name: Some(MergeSide::From),
        primary_email: Some(MergeSide::From),
        name: None,
    };
    let done = w
        .merges()
        .merge_person_with(&w.admin, loser, survivor, &choices)
        .await
        .unwrap();
    assert_eq!(
        display_name(&w, survivor).await.as_deref(),
        Some("Lena Loser")
    );
    assert_eq!(
        emails(&w, survivor).await,
        vec![
            ("lena@choice.example".to_owned(), true),
            ("sam@choice.example".to_owned(), false)
        ]
    );
    let stored: Value =
        sqlx::query_scalar("SELECT choices FROM directory.merge_record WHERE id = $1")
            .bind(done.merge_record)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        stored["directory"],
        json!({"display_name": "from", "primary_email": "from"})
    );

    // `Into` and absent change nothing.
    let (_, survivor) = w.person("Tia Survivor", "tia@choice.example").await;
    let (_, loser) = w.person("Leo Loser", "leo@choice.example").await;
    let choices = MergeChoices {
        display_name: Some(MergeSide::Into),
        ..MergeChoices::default()
    };
    w.merges()
        .merge_person_with(&w.admin, loser, survivor, &choices)
        .await
        .unwrap();
    assert_eq!(
        display_name(&w, survivor).await.as_deref(),
        Some("Tia Survivor")
    );
    assert_eq!(
        emails(&w, survivor).await,
        vec![
            ("leo@choice.example".to_owned(), false),
            ("tia@choice.example".to_owned(), true)
        ]
    );
}

/// The organization's name choice.
#[tokio::test]
async fn organization_merge_applies_the_name_choice() {
    let w = world().await;
    let (_, survivor) = w.company("Stay Corp", "stay.example").await;
    let (_, loser) = w.company("Go Corp", "go.example").await;
    let choices = MergeChoices {
        name: Some(MergeSide::From),
        ..MergeChoices::default()
    };
    w.merges()
        .merge_organization_with(&w.admin, loser, survivor, &choices)
        .await
        .unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM directory.organization WHERE id = $1")
        .bind(survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Go Corp");
}

/// The CRM's person and its primary email, as the CRM holds them.
async fn crm_person(w: &W, id: Uuid) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT p.full_name, (SELECT e.email FROM crm.person_email e \
         WHERE e.person_id = p.id AND e.is_primary) FROM crm.person p WHERE p.id = $1",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

/// The choices of a merge started in the Directory survive the CRM's consumer: the CRM applies the
/// recorded sides to its own survivor, so the Directory and the CRM agree after it runs (the
/// CRM's reverse write must not undo the choice).
#[tokio::test]
async fn directory_merge_choices_survive_the_crm_consumer() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@keep.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@keep.example").await;
    let choices = MergeChoices {
        display_name: Some(MergeSide::From),
        primary_email: Some(MergeSide::From),
        name: None,
    };
    w.merges()
        .merge_person_with(&w.admin, loser, survivor, &choices)
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(
        display_name(&w, survivor).await.as_deref(),
        Some("Lena Loser"),
        "the Directory survivor"
    );
    assert_eq!(
        emails(&w, survivor)
            .await
            .into_iter()
            .find(|(_, primary)| *primary)
            .map(|(e, _)| e)
            .as_deref(),
        Some("lena@keep.example"),
        "the Directory survivor's primary email"
    );
    let (name, primary) = crm_person(&w, survivor).await;
    assert_eq!(name.as_deref(), Some("Lena Loser"), "the CRM survivor");
    assert_eq!(
        primary.as_deref(),
        Some("lena@keep.example"),
        "the CRM survivor's primary email"
    );

    let (_, survivor) = w.company("Stay Corp", "stay-keep.example").await;
    let (_, loser) = w.company("Go Corp", "go-keep.example").await;
    let choices = MergeChoices {
        name: Some(MergeSide::From),
        ..MergeChoices::default()
    };
    w.merges()
        .merge_organization_with(&w.admin, loser, survivor, &choices)
        .await
        .unwrap();
    w.drain().await;
    let directory: String =
        sqlx::query_scalar("SELECT name FROM directory.organization WHERE id = $1")
            .bind(survivor)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let crm: String = sqlx::query_scalar("SELECT name FROM crm.company WHERE id = $1")
        .bind(survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(directory, "Go Corp", "the Directory survivor");
    assert_eq!(crm, "Go Corp", "the CRM survivor");
}

pub(crate) async fn advisory_waiter(w: &W) -> bool {
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks l JOIN pg_stat_activity a ON a.pid = l.pid \
             WHERE l.locktype = 'advisory' AND NOT l.granted AND a.datname = current_database()",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        if n > 0 {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    false
}

/// A merge started in the Directory takes the shared merge and erasure lock first: it waits for
/// a running erasure (exclusive holder) and changes nothing meanwhile.
#[tokio::test]
async fn a_directory_merge_waits_for_a_running_erasure() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@lock.example").await;
    let loser = w.web_person("web-analytics", "wes@lock.example").await;
    let mut erasing = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut *erasing)
        .await
        .unwrap();
    let merge = {
        let (merges, admin) = (w.merges(), w.admin.clone());
        tokio::spawn(async move { merges.merge_person(&admin, loser, survivor).await })
    };
    assert!(advisory_waiter(&w).await, "the merge waits for the erasure");
    assert!(!merge.is_finished());
    assert_eq!(
        w.count("SELECT count(*) FROM directory.merge_record").await,
        0
    );
    erasing.commit().await.unwrap();
    merge.await.unwrap().expect("the merge succeeds");
    assert_eq!(
        w.count("SELECT count(*) FROM directory.merge_record").await,
        1
    );
}

/// With isolation on, a merge of two entities in an archived project is refused and writes
/// nothing.
#[tokio::test]
async fn merge_refused_in_an_archived_project() {
    use wrapt_projects_api::{NewProject, ProjectId, ProjectsService};
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@archived.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@archived.example").await;
    let platform = &w.t.app.platform;
    let system = Ctx::system("test", w.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    let project = platform
        .projects
        .create(
            &w.admin,
            NewProject {
                slug: "frozen".to_owned(),
                name: "Frozen".to_owned(),
                description: String::new(),
                currency: None,
            },
        )
        .await
        .unwrap();
    let project: ProjectId = project.id;
    for t in ["person", "identifier"] {
        sqlx::query(wrapt_db_sql(t))
            .bind(project.as_uuid())
            .bind(vec![loser, survivor])
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    platform.projects.archive(&w.admin, project).await.unwrap();
    let admin = {
        let principal = w.admin.principal().clone().with_projects(ProjectSet::All);
        let clock: std::sync::Arc<dyn wrapt_core::time::Clock> = w.t.clock.clone();
        Ctx::builder(w.admin.actor().clone(), principal, clock)
            .build()
            .unwrap()
    };
    let error = w
        .merges()
        .merge_person(&admin, loser, survivor)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        DirectoryError::Refused("project_archived".to_owned())
    );
    assert_eq!(
        w.count("SELECT count(*) FROM directory.merge_record").await,
        0
    );
    assert_eq!(
        w.count("SELECT count(*) FROM directory.person WHERE status = 'merged'")
            .await,
        0
    );
}

fn wrapt_db_sql(table: &str) -> &'static str {
    match table {
        "person" => "UPDATE directory.person SET project_id = $1 WHERE id = ANY($2)",
        _ => "UPDATE directory.identifier SET project_id = $1 WHERE entity_id = ANY($2)",
    }
}

/// Erasing the survivor removes the merge record's trail with its values, as before.
#[tokio::test]
async fn erasure_after_a_merge_removes_the_merge_trail() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@erase.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@erase.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let (moved, _) = record(&w, done.merge_record).await;
    assert_eq!(moved["format"], 2);

    let handler =
        wrapt_crm::CrmPrivacyHandler::new(wrapt_app::modules::crm::privacy(&w.t.app.platform))
            .with_person_trash_days(30);
    let pcx = PrivacyCtx::system("crm", w.t.clock.clone(), LegalHolds::default(), None);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["sam@erase.example".to_owned()];
    handler
        .erase(&pcx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let rows: Vec<(Value, Value)> =
        sqlx::query_as("SELECT moved, snapshot FROM directory.merge_record WHERE id = $1")
            .bind(done.merge_record)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    for (moved, snapshot) in rows {
        assert_eq!(moved, json!({}));
        assert_eq!(snapshot, json!({"redacted": true}));
    }
}
