//! The composed seed (CC4 H2, D20): the app's own seeders on a fresh database, Tasks first, then
//! Meetings (its suggested tasks) and the CRM, once; a second run changes nothing.
use super::fixture::World;
use wrapt_app::seed::{self, Dataset};

const BOARD: &str = "/api/v1/crm/pipelines/{slug}/board";

async fn state(w: &World) -> (Vec<i64>, Vec<i64>) {
    let db = w.t.test.admin();
    let mut counts = Vec::new();
    for sql in [
        "SELECT count(*) FROM crm.company",
        "SELECT count(*) FROM crm.deal",
        "SELECT count(*) FROM crm.person",
        "SELECT count(*) FROM crm.affiliation",
        "SELECT count(*) FROM crm.deal WHERE next_action_task_id IS NOT NULL",
        "SELECT count(*) FROM tasks.task",
        "SELECT coalesce(sum(version), 0)::bigint FROM crm.deal",
    ] {
        counts.push(sqlx::query_scalar(sql).fetch_one(db).await.unwrap());
    }
    let tasks = sqlx::query_scalar("SELECT number FROM tasks.task ORDER BY number")
        .fetch_all(db)
        .await
        .unwrap();
    (counts, tasks)
}

#[tokio::test]
async fn the_composed_seed_builds_the_board_once_after_tasks() {
    let w = World::new().await;
    seed::run(&w.t.app, Dataset::Sample).await.unwrap();
    w.drain().await;
    let (first, tasks) = state(&w).await;
    assert_eq!(first[..5], [12, 12, 17, 17, 4]);
    // Tasks seeded its fifteen first, Meetings its five suggested tasks next (they go through
    // Tasks, C1), and the CRM's four next actions are the tasks after all of those.
    assert_eq!(first[5], 24);
    assert_eq!(tasks.len(), 24);
    // Only fictional data.
    let domains: Vec<String> = sqlx::query_scalar("SELECT domain FROM crm.company_domain")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    assert!(
        domains.iter().all(|d| d.ends_with(".example")),
        "{domains:?}"
    );
    let emails: Vec<String> = sqlx::query_scalar("SELECT email FROM crm.person_email")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    assert!(emails.iter().all(|e| e.ends_with(".example")), "{emails:?}");

    // The board shows the mockup's columns.
    let (status, board) = w
        .get(
            &w.maya,
            BOARD,
            "/api/v1/crm/pipelines/sales/board?project=default",
        )
        .await;
    assert_eq!(status, 200, "{board}");
    let counts: Vec<(String, i64)> = board["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["key"].as_str().unwrap().to_owned(),
                c["count"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        counts,
        [
            ("inbound".to_owned(), 3),
            ("contacted".to_owned(), 2),
            ("demo".to_owned(), 2),
            ("pilot".to_owned(), 2),
            ("won".to_owned(), 2),
            ("lost".to_owned(), 1),
        ]
    );

    seed::run(&w.t.app, Dataset::Sample).await.unwrap();
    w.drain().await;
    let (second, tasks_again) = state(&w).await;
    assert_eq!(second, first);
    assert_eq!(tasks_again, tasks);
}
