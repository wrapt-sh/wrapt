//! `wrapt-server seed` for Notes (plan D23): fictional spaces and pages created through the
//! service as Maya, idempotent by title.

use wrapt_app::seed::{self, Dataset};

use crate::support::{app_with, sync_jobs};

#[tokio::test]
async fn seeding_twice_creates_the_spaces_and_pages_once() {
    let t = app_with(vec![]).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();

    let spaces: Vec<(String, String)> =
        sqlx::query_as("SELECT name, kind FROM notes.space WHERE kind <> 'private' ORDER BY name")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        spaces,
        [
            ("Customers", "workspace"),
            ("Engineering", "workspace"),
            ("Growth", "workspace"),
            ("Leadership", "restricted"),
            ("Product", "workspace"),
        ]
        .map(|(n, k)| (n.to_owned(), k.to_owned()))
    );
    let pages = |t: &crate::support::TestApp| {
        let pool = t.test.admin().clone();
        async move {
            sqlx::query_as::<_, (String, Option<String>, String, String)>(
                "SELECT n.title, p.title, s.name, n.visibility
                 FROM notes.note n JOIN notes.space s ON s.id = n.space_id
                 LEFT JOIN notes.note p ON p.id = n.parent_id
                 WHERE n.deleted_at IS NULL ORDER BY n.number",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let first = pages(&t).await;
    assert_eq!(first.len(), 9, "{first:?}");
    // Nesting and the restricted page.
    assert!(first.iter().any(|(title, parent, ..)| {
        title == "Fictional launch checklist"
            && parent.as_deref() == Some("Fictional product roadmap")
    }));
    assert!(first.iter().any(|(title, _, space, visibility)| {
        title == "Fictional leadership agenda"
            && space == "Leadership"
            && visibility == "restricted"
    }));

    // The bodies are projected: headings, a to-do, a table, a callout, a chip and a mention.
    let markdown: String =
        sqlx::query_scalar("SELECT string_agg(pr.markdown, E'\\n') FROM notes.projection pr")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    for needle in ["# Roadmap", "- [ ]", "| Part | Owner |", "[[T-1]]", "@maya"] {
        assert!(markdown.contains(needle), "{needle} missing");
    }
    assert!(markdown.contains("[!NOTE]") || markdown.contains("NOTE"));

    // One page is attached to the first task.
    let attached: Vec<(String,)> = sqlx::query_as(
        "SELECT n.title FROM graph.link l
         JOIN notes.note n ON n.id = l.from_id
         JOIN graph.entity e ON e.id = l.to_id
         WHERE l.kind = 'attached' AND e.prefix = 'T' AND e.number = 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(attached, [("Fictional product roadmap".to_owned(),)]);

    // Seeding again changes nothing.
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    assert_eq!(pages(&t).await, first);
    let space_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.space WHERE kind <> 'private'")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(space_count, 5);
}
