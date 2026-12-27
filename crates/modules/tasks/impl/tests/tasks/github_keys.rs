//! Key detection for GitHub links (ADR-0035 Decision 3 and 4, plan D3): the link table, lists
//! after one magic word, aliases, merged keys, non-task and unknown keys.
use crate::support::{Fx, create, member};
use uuid::Uuid;
use wrapt_core::refs::HumanKey;
use wrapt_graph::AliasReason;
use wrapt_tasks::github::keys::{
    Candidate, KeySource, MAX_CANDIDATES, TaskKey, extract, resolve_tasks,
};
use wrapt_tasks_api::{CreateTask, Mode};

fn found(
    branch: Option<&str>,
    title: Option<&str>,
    body: Option<&str>,
) -> Vec<(String, bool, &'static str)> {
    extract(branch, title, body)
        .into_iter()
        .map(|c| (c.key, c.closing, c.source.as_str()))
        .collect()
}
fn one(branch: Option<&str>, title: Option<&str>, body: Option<&str>) -> (bool, &'static str) {
    let all = found(branch, title, body);
    assert_eq!(all.len(), 1, "{all:?}");
    (all[0].1, all[0].2)
}

#[test]
fn a_branch_name_closes_whatever_its_prefix() {
    for branch in [
        "t-1/slug",
        "maya/t-1-uncovered-specs",
        "feature/T-1-x",
        "T-1",
        "maya/t-1",
    ] {
        assert_eq!(
            one(Some(branch), None, None),
            (true, "branch_name"),
            "{branch}"
        );
    }
    assert_eq!(
        found(Some("maya/t-205-uncovered-specs"), None, None)[0].0,
        "T-205"
    );
}

#[test]
fn a_title_closes_unless_a_non_closing_word_precedes_the_key() {
    assert_eq!(
        one(None, Some("Cover the gaps (T-1)"), None),
        (true, "title")
    );
    assert_eq!(
        one(None, Some("T-1: cover the gaps"), None),
        (true, "title")
    );
    assert_eq!(one(None, Some("Fixes T-1"), None), (true, "title"));
    for title in [
        "Ref T-1",
        "Refs T-1",
        "refs: T-1",
        "References T-1",
        "Part of T-1",
        "part  of T-1",
        "Related to T-1",
        "Contributes to T-1",
        "Towards T-1",
        "Part of (T-1)",
        "RELATED TO #T-1",
    ] {
        assert_eq!(one(None, Some(title), None), (false, "title"), "{title}");
    }
}

#[test]
fn a_body_closes_only_after_a_closing_word_including_ing_forms() {
    for word in [
        "close",
        "closes",
        "closed",
        "closing",
        "fix",
        "fixes",
        "fixed",
        "fixing",
        "resolve",
        "resolves",
        "resolved",
        "resolving",
        "complete",
        "completes",
        "completed",
        "completing",
        "Closes",
        "FIXES",
    ] {
        let body = format!("This {word} T-1.");
        assert_eq!(one(None, None, Some(&body)), (true, "body"), "{word}");
        let colon = format!("{word}: T-1");
        assert_eq!(one(None, None, Some(&colon)), (true, "body"), "{colon}");
    }
}

#[test]
fn a_body_after_a_non_closing_word_or_without_a_magic_word_does_not_close() {
    for body in [
        "Ref T-1",
        "Refs T-1",
        "References T-1",
        "Part of T-1",
        "Related to T-1",
        "Contributes to T-1",
        "Towards T-1",
        "See T-1 for details",
        "T-1",
        "Discussed in T-1 and T-2 earlier",
        "Closes the loop on T-1",
        "prefix T-1",
    ] {
        let all = found(None, None, Some(body));
        assert!(
            all.iter()
                .all(|(_, closing, source)| !closing && *source == "body"),
            "{body}: {all:?}"
        );
        assert!(!all.is_empty());
    }
}

#[test]
fn one_magic_word_covers_a_list_of_keys() {
    let all = found(None, None, Some("Fixes T-1, T-2 and T-3"));
    assert_eq!(
        all,
        [
            ("T-1".into(), true, "body"),
            ("T-2".into(), true, "body"),
            ("T-3".into(), true, "body")
        ]
    );
    let all = found(None, None, Some("Part of T-9, T-10 & T-11"));
    assert!(
        all.iter().all(|(_, closing, _)| !closing) && all.len() == 3,
        "{all:?}"
    );
    let all = found(None, None, Some("Closes T-1\nSee T-2"));
    assert_eq!(
        all,
        [("T-1".into(), true, "body"), ("T-2".into(), false, "body")]
    );
}

#[test]
fn a_key_found_in_several_places_closes_if_any_occurrence_does_and_keeps_the_strongest_source() {
    assert_eq!(
        found(Some("t-1/x"), Some("Part of T-1"), Some("Ref T-1")),
        [("T-1".into(), true, "branch_name")]
    );
    assert_eq!(
        found(None, Some("Part of T-1"), Some("Closes T-1")),
        [("T-1".into(), true, "title")]
    );
    assert_eq!(
        found(None, None, Some("See T-1. Fixes T-1")),
        [("T-1".into(), true, "body")]
    );
    assert_eq!(
        found(None, Some("Part of T-1"), Some("See T-1")),
        [("T-1".into(), false, "title")]
    );
}

#[test]
fn candidates_are_normalized_distinct_and_capped_at_fifty_in_order() {
    assert_eq!(
        found(None, Some("t-2 and T-2, then t-1"), None)
            .into_iter()
            .map(|c| c.0)
            .collect::<Vec<_>>(),
        ["T-2", "T-1"]
    );
    let body: String = (1..=80).map(|n| format!("T-{n} ")).collect();
    let all = found(Some("t-90/x"), None, Some(&body));
    assert_eq!(all.len(), MAX_CANDIDATES);
    assert_eq!(all[0].0, "T-90");
    assert_eq!(all[1].0, "T-1");
    assert_eq!(all.last().unwrap().0, "T-49");
}

fn keys(list: &[TaskKey]) -> Vec<(&str, bool, &'static str)> {
    list.iter()
        .map(|t| (t.key.as_str(), t.closing, t.source.as_str()))
        .collect()
}

async fn task(fx: &Fx, title: &str) -> (String, Uuid) {
    let made = fx
        .service
        .create(&fx.cx(member(1)), create(title))
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM tasks.task WHERE title = $1")
        .bind(title)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (made.key, id)
}

async fn resolve(fx: &Fx, candidates: &[Candidate]) -> Vec<TaskKey> {
    let mut tx = fx.tx().await;
    let out = resolve_tasks(&fx.graph, &mut tx, candidates).await.unwrap();
    tx.rollback().await.unwrap();
    out
}

#[tokio::test]
async fn only_live_tasks_survive_resolution() {
    let fx = Fx::new().await;
    let (k1, id1) = task(&fx, "First fictional task").await;
    let (k2, _) = task(&fx, "Second fictional task").await;
    assert_eq!((k1.as_str(), k2.as_str()), ("T-1", "T-2"));
    fx.service
        .delete(&fx.cx(member(1)), "T-2", None)
        .await
        .unwrap();
    let text = "Fixes T-1, T-2, T-99, TH-1, AB-12 and SHA-256; UTF-8 is not a key";
    let resolved = resolve(&fx, &extract(None, None, Some(text))).await;
    assert_eq!(keys(&resolved), [("T-1", true, "body")]);
    assert_eq!(resolved[0].task_id, id1);
    assert!(
        resolve(&fx, &extract(None, Some("SHA-256 and UTF-8"), None))
            .await
            .is_empty()
    );
    assert!(resolve(&fx, &[]).await.is_empty());
}

#[tokio::test]
async fn candidates_that_are_not_reference_syntax_are_dropped_before_resolving() {
    let fx = Fx::new().await;
    task(&fx, "First fictional task").await;
    let odd = |key: &str| Candidate {
        key: key.into(),
        closing: true,
        source: KeySource::Title,
    };
    let out = resolve(&fx, &[odd("T-0"), odd("not a key"), odd("T-1"), odd("")]).await;
    assert_eq!(keys(&out), [("T-1", true, "title")]);
}

#[tokio::test]
async fn an_imported_alias_resolves_to_its_task_with_the_canonical_key() {
    let fx = Fx::new().await;
    let (_, id) = task(&fx, "Imported fictional task").await;
    let mut tx = fx.tx().await;
    fx.graph
        .add_alias(
            &mut tx,
            "ENG-123".parse::<HumanKey>().unwrap(),
            id,
            AliasReason::Imported,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let resolved = resolve(
        &fx,
        &extract(Some("maya/eng-123-fix"), Some("Part of T-1"), None),
    )
    .await;
    // The alias and the canonical key end at one task: merged, closing, strongest source.
    assert_eq!(keys(&resolved), [("T-1", true, "branch_name")]);
    assert_eq!(resolved[0].task_id, id);
    let resolved = resolve(&fx, &extract(None, Some("ENG-123 and ENG-124"), None)).await;
    assert_eq!(keys(&resolved), [("T-1", true, "title")]);
}

#[tokio::test]
async fn a_merged_key_follows_the_redirect_to_the_survivor() {
    let fx = Fx::new().await;
    let (_, winner) = task(&fx, "Survivor fictional task").await;
    let (_, loser) = task(&fx, "Merged fictional task").await;
    let mut tx = fx.tx().await;
    fx.graph.merge(&mut tx, loser, winner).await.unwrap();
    tx.commit().await.unwrap();
    let resolved = resolve(&fx, &extract(Some("t-2/x"), None, None)).await;
    assert_eq!(keys(&resolved), [("T-1", true, "branch_name")]);
    assert_eq!(resolved[0].task_id, winner);
}

#[tokio::test]
async fn a_suggested_task_is_linked_like_any_other() {
    let fx = Fx::new().await;
    let cx = wrapt_core::Ctx::system("meetings", fx.clock.clone());
    let mut input: CreateTask = create("Suggested fictional task");
    input.mode = Some(Mode::Suggest);
    let made = fx.service.create(&cx, input).await.unwrap();
    let resolved = resolve(
        &fx,
        &extract(None, Some(&format!("Work on {}", made.key)), None),
    )
    .await;
    assert_eq!(keys(&resolved), [(made.key.as_str(), true, "title")]);
}

#[tokio::test]
async fn keys_of_another_module_are_ignored() {
    use wrapt_db::Schema;
    use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, PrefixSpec};
    static NOTES: ModuleGraph = ModuleGraph {
        schema: Schema::new("notes"),
        module: "notes",
        prefixes: &[PrefixSpec {
            prefix: wrapt_core::refs::Prefix::new("N"),
            module: "notes",
            entity_type: "note",
            children: &[],
            autodetect: true,
            route: "/notes/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    };
    let fx = Fx::new().await;
    task(&fx, "First fictional task").await;
    let graph = Graph::new(
        GraphRegistry::builder()
            .module(wrapt_tasks::module_graph())
            .module(NOTES.clone())
            .build()
            .unwrap(),
    );
    graph
        .sync_registry(fx.test.db(), &fx.cx(member(1)))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility)
         VALUES ($1, 'N', 1, 'notes', 'note', 'Fictional note', 'org')",
    )
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut tx = fx.tx().await;
    let out = resolve_tasks(&graph, &mut tx, &extract(None, Some("N-1 and T-1"), None))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(keys(&out), [("T-1", true, "title")]);
}
