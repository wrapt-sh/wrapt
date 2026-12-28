//! The undo of a merge in the Directory (ADR-0126 section 8, OD4 a, plan DR5c part 2): the rows a
//! merge moved come back, what changed after the merge stays as it is and is reported, and the
//! refusals write nothing. Needs `WRAPT_TEST_DATABASE_URL`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_db::{Schema, Tx};
use wrapt_directory::DirectoryReader;
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, DirectoryError, DirectoryReads, EnsurePerson, MergeChoices,
    MergeSide, OrganizationLink, UnmergeDone,
};
use wrapt_plugins_api::{PluginState, PluginsService};
use wrapt_privacy_api::{
    EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use crate::merge::{W, force_state, world};
use crate::merge_record::advisory_waiter;
use crate::support::MAYA;

fn refused(rule: &str) -> DirectoryError {
    DirectoryError::Refused(rule.to_owned())
}

/// A graph link of the kind that allows any ends.
async fn link(w: &W, from: Uuid, to: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) \
         SELECT gen_random_uuid(), $1, $2, (SELECT kind FROM graph.link_kind \
             WHERE allowed_from IS NULL AND allowed_to IS NULL ORDER BY kind LIMIT 1), 'test', \
             $3, '{}'::jsonb RETURNING id",
    )
    .bind(from)
    .bind(to)
    .bind(MAYA.as_uuid())
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}

/// A current `works_at` relation with one assertion by `source`.
async fn works_at(w: &W, from: Uuid, to: Uuid, source: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO directory.relation (id, project_id, kind, from_id, to_id) \
         VALUES ($1, $2, 'works_at', $3, $4)",
    )
    .bind(id)
    .bind(DEFAULT_PROJECT_ID)
    .bind(from)
    .bind(to)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO directory.relation_assertion (id, relation_id, project_id, source_plugin, \
         method) VALUES ($1, $2, $3, $4, 'manual')",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(DEFAULT_PROJECT_ID)
    .bind(source)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    id
}

async fn lines(w: &W, sql: &str, ids: &[Uuid]) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(ids)
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    rows.sort();
    rows
}

/// The Directory's and the graph's current rows around `ids`, as sorted text (versions and times
/// left out: an undo bumps them).
async fn state(w: &W, ids: &[Uuid]) -> Vec<Vec<String>> {
    let queries = [
        "SELECT concat_ws('|', id, status, coalesce(display_name, ''), \
           coalesce(merged_into::text, ''), array_to_string(sources, ',')) \
         FROM directory.person WHERE id = ANY($1)",
        "SELECT concat_ws('|', id, status, name, coalesce(merged_into::text, ''), \
           array_to_string(sources, ',')) FROM directory.organization WHERE id = ANY($1)",
        "SELECT concat_ws('|', id, entity_id, kind, value_norm, is_primary) \
         FROM directory.identifier WHERE entity_id = ANY($1) AND valid_to IS NULL",
        "SELECT concat_ws('|', a.id, a.identifier_id, a.source_plugin) \
         FROM directory.identifier_assertion a JOIN directory.identifier i ON i.id = a.identifier_id \
         WHERE i.entity_id = ANY($1) AND a.valid_to IS NULL AND i.valid_to IS NULL",
        "SELECT concat_ws('|', id, kind, from_id, to_id) FROM directory.relation \
         WHERE (from_id = ANY($1) OR to_id = ANY($1)) AND valid_to IS NULL",
        "SELECT concat_ws('|', a.id, a.relation_id, a.source_plugin) \
         FROM directory.relation_assertion a JOIN directory.relation r ON r.id = a.relation_id \
         WHERE (r.from_id = ANY($1) OR r.to_id = ANY($1)) AND a.valid_to IS NULL \
           AND r.valid_to IS NULL",
        "SELECT concat_ws('|', id, state, title, coalesce(merged_into::text, ''), \
           coalesce(chip_state, '')) FROM graph.entity WHERE id = ANY($1)",
        "SELECT concat_ws('|', alias, entity_id) FROM graph.alias WHERE entity_id = ANY($1)",
        "SELECT concat_ws('|', id, from_id, to_id, kind) FROM graph.link \
         WHERE from_id = ANY($1) OR to_id = ANY($1)",
    ];
    let mut out = Vec::new();
    for sql in queries {
        out.push(lines(w, sql, ids).await);
    }
    out
}

async fn undone(w: &W, record: Uuid) -> bool {
    w.count(&format!(
        "SELECT count(*) FROM directory.merge_record WHERE id = '{record}' AND undone_at IS NOT NULL"
    ))
    .await
        == 1
}

async fn nothing_undone(w: &W) -> bool {
    w.count("SELECT count(*) FROM directory.merge_record WHERE undone_at IS NOT NULL")
        .await
        == 0
}

fn from_choices() -> MergeChoices {
    MergeChoices {
        display_name: Some(MergeSide::From),
        primary_email: Some(MergeSide::From),
        name: Some(MergeSide::From),
    }
}

/// A person merge with a name and primary-email choice, relations and graph links on both sides,
/// then undone: the Directory's rows (ids included) and the graph are exactly as before.
#[tokio::test]
async fn unmerge_round_trip() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@undo.example").await;
    let loser = w.web_person("web-analytics", "wes@undo.example").await;
    let (_, other) = w.person("Olga Other", "olga@undo.example").await;
    let (_, org_a) = w.company("Alpha Undo", "alpha-undo.example").await;
    let (_, org_b) = w.company("Beta Undo", "beta-undo.example").await;
    let (_, shared) = w.company("Shared Undo", "shared-undo.example").await;
    works_at(&w, loser, org_a, "web-analytics").await;
    works_at(&w, loser, shared, "crm").await;
    works_at(&w, survivor, org_b, "crm").await;
    works_at(&w, survivor, shared, "crm").await;
    link(&w, other, loser).await;
    link(&w, loser, org_a).await;
    link(&w, loser, survivor).await;
    link(&w, survivor, other).await;
    let ids = [loser, survivor, other, org_a, org_b, shared];
    let before = state(&w, &ids).await;

    let done = w
        .merges()
        .merge_person_with(&w.admin, loser, survivor, &from_choices())
        .await
        .unwrap();
    assert_ne!(state(&w, &ids).await, before, "the merge changed the rows");
    let undo = w
        .merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    assert_eq!(undo.merge_record, done.merge_record);
    assert_eq!(undo.from_ref, done.loser_ref);
    assert_eq!(undo.into_ref, done.survivor_ref);
    assert!(undo.kept.is_empty(), "{:?}", undo.kept);
    assert!(undo.restored.identifiers > 0 && undo.restored.relations > 0);
    assert!(undo.restored.graph_links > 0 && undo.restored.aliases >= 0);
    assert_eq!(state(&w, &ids).await, before);
    assert!(undone(&w, done.merge_record).await);
    let result: Value =
        sqlx::query_scalar("SELECT undo_result FROM directory.merge_record WHERE id = $1")
            .bind(done.merge_record)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert!(
        !result.to_string().contains("example"),
        "ids and counts only: {result}"
    );
    assert_eq!(w.events("directory.person.unmerged").await, 1);
    let graph: (String, Option<Uuid>) =
        sqlx::query_as("SELECT state, merged_into FROM graph.entity WHERE id = $1")
            .bind(loser)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(graph, ("active".to_owned(), None));
}

/// The same for two organizations (the persons' `works_at` relations end at them).
#[tokio::test]
async fn unmerge_round_trip_organization() {
    let w = world().await;
    let (_, survivor) = w.company("Stay Undo", "stay-undo.example").await;
    let (_, loser) = w.company("Go Undo", "go-undo.example").await;
    let (_, p1) = w.person("Pia One", "pia@undo-org.example").await;
    let (_, p2) = w.person("Pit Two", "pit@undo-org.example").await;
    let (_, p3) = w.person("Pam Three", "pam@undo-org.example").await;
    works_at(&w, p1, loser, "crm").await;
    works_at(&w, p2, survivor, "crm").await;
    works_at(&w, p3, loser, "web-analytics").await;
    works_at(&w, p3, survivor, "crm").await;
    link(&w, p1, loser).await;
    link(&w, loser, p2).await;
    let ids = [loser, survivor, p1, p2, p3];
    let before = state(&w, &ids).await;

    let done = w
        .merges()
        .merge_organization_with(&w.admin, loser, survivor, &from_choices())
        .await
        .unwrap();
    let name: String = sqlx::query_scalar("SELECT name FROM directory.organization WHERE id = $1")
        .bind(survivor)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(name, "Go Undo");
    let undo = w
        .merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    assert!(undo.kept.is_empty(), "{:?}", undo.kept);
    assert_eq!(state(&w, &ids).await, before);
    assert_eq!(w.events("directory.organization.unmerged").await, 1);
    assert_eq!(w.events("directory.person.unmerged").await, 0);
}

/// An earlier merge cannot be undone while the survivor was merged again: undo the later merge
/// first, then the earlier one.
#[tokio::test]
async fn unmerge_refused_after_later_merge() {
    let w = world().await;
    let (_, c) = w.person("Cora Third", "cora@later.example").await;
    let (_, b) = w.person("Ben Second", "ben@later.example").await;
    let a = w.web_person("web-analytics", "wes@later.example").await;
    let ids = [a, b, c];
    let before = state(&w, &ids).await;
    let first = w.merges().merge_person(&w.admin, a, b).await.unwrap();
    let second = w.merges().merge_person(&w.admin, b, c).await.unwrap();
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, first.merge_record)
            .await
            .unwrap_err(),
        refused("unmerge_conflict")
    );
    assert!(nothing_undone(&w).await);
    w.merges()
        .unmerge(&w.admin, second.merge_record)
        .await
        .unwrap();
    let undo = w
        .merges()
        .unmerge(&w.admin, first.merge_record)
        .await
        .unwrap();
    assert!(undo.kept.is_empty(), "{:?}", undo.kept);
    assert_eq!(state(&w, &ids).await, before);
}

/// Past the window nothing is undone.
#[tokio::test]
async fn unmerge_refused_after_window() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@window.example").await;
    let loser = w.web_person("web-analytics", "wes@window.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE directory.merge_record SET undo_until = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(done.merge_record)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap_err(),
        refused("unmerge_window_closed")
    );
    assert!(nothing_undone(&w).await);
    assert_eq!(w.events("directory.person.unmerged").await, 0);
    let status: String = sqlx::query_scalar("SELECT status FROM directory.person WHERE id = $1")
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "merged");
}

/// A member, an agent and a scoped token without admin are refused; nothing changes. An unknown
/// record is not found for an administrator.
#[tokio::test]
async fn unmerge_refused_for_members_and_agents() {
    use std::sync::Arc;
    use wrapt_core::principal::{
        DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeLevel, ScopeSet,
    };
    use wrapt_core::time::Clock;
    use wrapt_core::{Actor, Ctx};
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@who.example").await;
    let loser = w.web_person("web-analytics", "wes@who.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let scoped = {
        let clock: Arc<dyn Clock> = w.t.clock.clone();
        let scopes: ScopeSet = [Scope::Module {
            module: "crm".parse().unwrap(),
            level: ScopeLevel::Write,
        }]
        .into_iter()
        .collect();
        let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Pat)
            .with_auth_time(clock.now())
            .with_data_classes(DataClassSet::ALL)
            .with_scopes(scopes);
        Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
            .build()
            .unwrap()
    };
    let session = |role, kind| {
        let clock: Arc<dyn Clock> = w.t.clock.clone();
        let principal = Principal::new(MAYA, role, kind)
            .with_auth_time(clock.now())
            .with_data_classes(DataClassSet::ALL);
        Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
            .build()
            .unwrap()
    };
    let callers = [
        ("member", session(Role::Member, PrincipalKind::Session)),
        ("agent", session(Role::Admin, PrincipalKind::Agent)),
        ("scoped token", scoped),
    ];
    for (who, cx) in callers {
        assert_eq!(
            w.merges()
                .unmerge(&cx, done.merge_record)
                .await
                .unwrap_err(),
            DirectoryError::Forbidden,
            "{who}"
        );
    }
    assert!(nothing_undone(&w).await);
    assert_eq!(w.events("directory.person.unmerged").await, 0);
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, Uuid::now_v7())
            .await
            .unwrap_err(),
        DirectoryError::NotFound
    );
}

#[tokio::test]
async fn unmerge_twice_is_refused() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@twice-undo.example").await;
    let loser = w
        .web_person("web-analytics", "wes@twice-undo.example")
        .await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    let after = state(&w, &[loser, survivor]).await;
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap_err(),
        refused("already_undone")
    );
    assert_eq!(state(&w, &[loser, survivor]).await, after);
    assert_eq!(w.events("directory.person.unmerged").await, 1);
}

/// A value the merge moved that another entity holds now cannot go back: the whole undo is
/// refused and nothing changes.
#[tokio::test]
async fn unmerge_refused_when_a_moved_value_belongs_to_another_entity() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@taken.example").await;
    let loser = w.web_person("web-analytics", "wes@taken.example").await;
    let (_, other) = w.person("Olga Other", "olga@taken.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    // The copy on the survivor is retracted and the address is asserted for another person.
    sqlx::query(
        "UPDATE directory.identifier SET valid_to = now() \
         WHERE entity_id = $1 AND value_norm = 'wes@taken.example' AND valid_to IS NULL",
    )
    .bind(survivor)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO directory.identifier (id, project_id, kind, value_norm, entity_id) \
         VALUES ($1, $2, 'email', 'wes@taken.example', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(DEFAULT_PROJECT_ID)
    .bind(other)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = state(&w, &[loser, survivor, other]).await;
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap_err(),
        refused("unmerge_conflict")
    );
    assert!(nothing_undone(&w).await);
    assert_eq!(state(&w, &[loser, survivor, other]).await, before);
    assert_eq!(w.events("directory.person.unmerged").await, 0);
}

/// The survivor renamed after the merge keeps its new name; an identifier copy closed after the
/// merge stays closed; both are reported.
#[tokio::test]
async fn undo_keeps_edit_made_after_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@edit.example").await;
    let loser = w.web_person("web-analytics", "wes@edit.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let copy: Uuid = sqlx::query_scalar(
        "SELECT id FROM directory.identifier WHERE entity_id = $1 \
         AND value_norm = 'wes@edit.example' AND valid_to IS NULL",
    )
    .bind(survivor)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE directory.identifier SET valid_to = now() WHERE id = $1")
        .bind(copy)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE directory.person SET display_name = 'Samantha Renamed', version = version + 1 \
         WHERE id = $1",
    )
    .bind(survivor)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let undo: UnmergeDone = w
        .merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    let name: String =
        sqlx::query_scalar("SELECT display_name FROM directory.person WHERE id = $1")
            .bind(survivor)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(name, "Samantha Renamed", "the newer name stays");
    assert!(
        undo.kept.iter().any(|k| k.table == "field"
            && k.field.as_deref() == Some("display_name")
            && k.reason == "changed_after_merge"),
        "{:?}",
        undo.kept
    );
    assert!(
        undo.kept.iter().any(|k| k.table == "identifier"
            && k.id == Some(copy)
            && k.reason == "deleted_after_merge"),
        "{:?}",
        undo.kept
    );
    let json = serde_json::to_string(&undo).unwrap();
    assert!(
        !json.contains("example") && !json.contains("Samantha"),
        "{json}"
    );
    // The address is held by nobody now; the loser is back.
    assert_eq!(
        w.count(
            "SELECT count(*) FROM directory.identifier \
             WHERE value_norm = 'wes@edit.example' AND valid_to IS NULL"
        )
        .await,
        0
    );
    let status: String = sqlx::query_scalar("SELECT status FROM directory.person WHERE id = $1")
        .bind(loser)
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "active");
    // The source only the loser brought leaves the survivor: nothing of it is asserted there.
    let sources: Vec<String> =
        sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1")
            .bind(survivor)
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(sources, vec!["crm".to_owned()]);
}

/// What a plugin says about an address after the merge is kept by the undo: the address goes back
/// to the person it belongs to, with the plugin's newer statement and not the one from before.
#[tokio::test]
async fn undo_keeps_a_statement_changed_after_the_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@stated.example").await;
    let loser = w.web_person("web-analytics", "wes@stated.example").await;
    let same = w.web_person("web-analytics", "ada@stated.example").await;
    let statement = |email: &'static str| {
        let pool = w.t.test.admin().clone();
        async move {
            sqlx::query_as::<_, (Uuid, String, String)>(
                "SELECT i.entity_id, a.method, a.evidence::text FROM directory.identifier i \
                 JOIN directory.identifier_assertion a ON a.identifier_id = i.id \
                 WHERE i.value_norm = $1 AND i.valid_to IS NULL AND a.valid_to IS NULL \
                   AND a.source_plugin = 'web-analytics'",
            )
            .bind(email)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let untouched = statement("ada@stated.example").await;
    assert_eq!(statement("wes@stated.example").await.1, "form");
    let mut records = Vec::new();
    for from in [loser, same] {
        let done = w
            .merges()
            .merge_person(&w.admin, from, survivor)
            .await
            .unwrap();
        records.push(done.merge_record);
    }

    // The visitor of the merged address signs up: Web's statement about it changes in place.
    let writer = wrapt_app::modules::directory::writer_for(&w.t.app.platform, "web-analytics");
    let mut tx = Tx::begin(w.t.test.db(), Schema::parse("web").unwrap(), &w.cx)
        .await
        .unwrap();
    let ensured = writer
        .ensure_person(
            &mut tx,
            &EnsurePerson {
                project: DEFAULT_PROJECT_ID,
                email: "wes@stated.example".to_owned(),
                display_name: None,
                policy: CreationPolicy::Never,
                method: AssertionMethod::ProductTrait,
                organization: OrganizationLink::None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ensured.person.unwrap().id, survivor);

    for record in records.into_iter().rev() {
        w.merges().unmerge(&w.admin, record).await.unwrap();
    }
    let (owner, method, _) = statement("wes@stated.example").await;
    assert_eq!((owner, method.as_str()), (loser, "product_trait"));
    assert_eq!(statement("ada@stated.example").await, untouched);
}

/// A link the merge moved to the survivor and that was deleted afterwards is not recreated; it is
/// reported.
#[tokio::test]
async fn undo_keeps_row_deleted_after_merge() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@deleted.example").await;
    let loser = w.web_person("web-analytics", "wes@deleted.example").await;
    let (_, other) = w.person("Olga Other", "olga@deleted.example").await;
    let gone = link(&w, other, loser).await;
    let kept = link(&w, loser, other).await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    sqlx::query("DELETE FROM graph.link WHERE id = $1")
        .bind(gone)
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let undo = w
        .merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    assert!(
        undo.kept.iter().any(|k| k.table == "graph_link"
            && k.id == Some(gone)
            && k.reason == "deleted_after_merge"),
        "{:?}",
        undo.kept
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM graph.link WHERE id = '{gone}'"
        ))
        .await,
        0,
        "not recreated"
    );
    assert_eq!(
        w.count(&format!(
            "SELECT count(*) FROM graph.link WHERE id = '{kept}' AND from_id = '{loser}'"
        ))
        .await,
        1,
        "the other link went back"
    );
}

/// An erasure of the survivor after the merge wins: the undo is refused, nothing reopens and no
/// erased value comes back.
#[tokio::test]
async fn unmerge_after_erasure_is_refused_and_brings_nothing_back() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@erased.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@erased.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let handler =
        wrapt_crm::CrmPrivacyHandler::new(wrapt_app::modules::crm::privacy(&w.t.app.platform))
            .with_person_trash_days(30);
    let pcx = PrivacyCtx::system("crm", w.t.clock.clone(), LegalHolds::default(), None);
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.emails = vec!["sam@erased.example".to_owned()];
    handler
        .erase(&pcx, &subject, EraseMode::Delete)
        .await
        .unwrap();
    let before = state(&w, &[loser, survivor]).await;
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap_err(),
        refused("unmerge_unavailable")
    );
    assert!(nothing_undone(&w).await);
    assert_eq!(state(&w, &[loser, survivor]).await, before);
    assert_eq!(
        w.count(
            "SELECT count(*) FROM directory.identifier \
             WHERE value_norm LIKE '%@erased.example' AND valid_to IS NULL"
        )
        .await,
        0
    );
    assert_eq!(w.events("directory.person.unmerged").await, 0);
}

/// A record written before undo existed (no `format: 2`) cannot be undone.
#[tokio::test]
async fn merges_made_before_undo_cannot_be_undone() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@old.example").await;
    let loser = w.web_person("web-analytics", "wes@old.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE directory.merge_record SET moved = '{\"identifiers\": 1, \"relations\": 0}' \
         WHERE id = $1",
    )
    .bind(done.merge_record)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let before = state(&w, &[loser, survivor]).await;
    assert_eq!(
        w.merges()
            .unmerge(&w.admin, done.merge_record)
            .await
            .unwrap_err(),
        refused("unmerge_unavailable")
    );
    assert!(nothing_undone(&w).await);
    assert_eq!(state(&w, &[loser, survivor]).await, before);
}

/// An undo takes the shared merge and erasure lock first: it waits for a running erasure and
/// changes nothing meanwhile.
#[tokio::test]
async fn an_unmerge_waits_for_a_running_erasure() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@wait.example").await;
    let loser = w.web_person("web-analytics", "wes@wait.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    let mut erasing = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
        .execute(&mut *erasing)
        .await
        .unwrap();
    let undo = {
        let (merges, admin) = (w.merges(), w.admin.clone());
        tokio::spawn(async move { merges.unmerge(&admin, done.merge_record).await })
    };
    assert!(advisory_waiter(&w).await, "the undo waits for the erasure");
    assert!(!undo.is_finished());
    assert!(nothing_undone(&w).await);
    erasing.commit().await.unwrap();
    undo.await.unwrap().expect("the undo succeeds");
    assert!(undone(&w, done.merge_record).await);
}

/// The event names the ids, keys and the plugin, and no name or address.
#[tokio::test]
async fn unmerged_event_payload_has_no_names_or_emails() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@payload.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@payload.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    let payload: Value = sqlx::query_scalar(
        "SELECT payload FROM events.outbox WHERE type = 'directory.person.unmerged'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        payload,
        json!({
            "from_id": loser,
            "from_ref": done.loser_ref,
            "into_id": survivor,
            "into_ref": done.survivor_ref,
            "merge_record_id": done.merge_record,
            "source_plugin": "directory",
        })
    );
    let text = payload.to_string();
    for value in ["example", "Sam", "Lena", "sam@", "lena@"] {
        assert!(!text.contains(value), "{value}: {text}");
    }
    // The events are consumed without a parked row.
    let report = w.drain().await;
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
}

/// `unmerges_since` pages the undone merges by undo time, not by merge time.
#[tokio::test]
async fn unmerges_since_orders_by_undo_time() {
    let w = world().await;
    let reads = DirectoryReader::new(w.t.app.platform.db.clone());
    let mut records = Vec::new();
    for n in 0..3 {
        let (_, survivor) = w
            .person("Sam Survivor", &format!("sam{n}@since.example"))
            .await;
        let loser = w
            .web_person("web-analytics", &format!("wes{n}@since.example"))
            .await;
        let done = w
            .merges()
            .merge_person(&w.admin, loser, survivor)
            .await
            .unwrap();
        records.push((done.merge_record, loser, survivor));
    }
    assert!(
        reads
            .unmerges_since(&w.cx, None, 10)
            .await
            .unwrap()
            .is_empty()
    );
    // Undo in the order 2, 0, 1.
    for n in [2, 0, 1] {
        w.merges().unmerge(&w.admin, records[n].0).await.unwrap();
    }
    let all = reads.unmerges_since(&w.cx, None, 10).await.unwrap();
    let order: Vec<Uuid> = all.iter().map(|u| u.merge_record).collect();
    assert_eq!(order, vec![records[2].0, records[0].0, records[1].0]);
    assert_eq!(all[0].from_id, records[2].1);
    assert_eq!(all[0].into_id, records[2].2);
    assert!(all[0].from_ref.starts_with("P-") && all[0].into_ref.starts_with("P-"));
    assert!(all[0].undone_at <= all[1].undone_at && all[1].undone_at <= all[2].undone_at);
    let page = reads.unmerges_since(&w.cx, None, 1).await.unwrap();
    assert_eq!(page.len(), 1);
    let rest = reads
        .unmerges_since(&w.cx, Some(page[0].watermark()), 10)
        .await
        .unwrap();
    assert_eq!(
        rest.iter().map(|u| u.merge_record).collect::<Vec<_>>(),
        vec![records[0].0, records[1].0]
    );
}

/// Search learns of an undo: the survivor's `directory.*.unmerged` event and the graph's
/// `graph.entity.unmerged` (subject: the entity that came back) re-index the two ends, and the
/// loser's document is there again.
#[tokio::test]
async fn undo_reindexes_both_ends() {
    let w = world().await;
    let provider = wrapt_directory::search_provider(
        w.t.app.platform.db.clone(),
        Some(wrapt_crm::search_facets(w.t.app.platform.db.clone())),
        std::sync::Arc::new(w.t.app.platform.plugin_gate.clone()),
    );
    for trigger in [
        "directory.person.unmerged",
        "directory.organization.unmerged",
        "graph.entity.unmerged",
    ] {
        assert!(provider.triggers().contains(&trigger), "{trigger}");
    }
    let (_, survivor) = w.person("Sam Survivor", "sam@reindex.example").await;
    let (_, loser) = w.person("Lena Loser", "lena@reindex.example").await;
    let done = w
        .merges()
        .merge_person(&w.admin, loser, survivor)
        .await
        .unwrap();
    assert!(provider.documents(&w.cx, loser).await.unwrap().is_none());
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    assert!(provider.documents(&w.cx, loser).await.unwrap().is_some());
    assert!(provider.documents(&w.cx, survivor).await.unwrap().is_some());
    // The events that carry the two subjects are in the outbox.
    for (kind, subject) in [
        ("directory.person.unmerged", survivor),
        ("graph.entity.unmerged", loser),
    ] {
        assert_eq!(
            w.count(&format!(
                "SELECT count(*) FROM events.outbox WHERE type = '{kind}' \
                 AND subject_id = '{subject}'"
            ))
            .await,
            1,
            "{kind}"
        );
    }
}

/// Web Analytics asserts the person with `email` (a form fill).
async fn web_asserts(w: &W, email: &str) {
    let writer = wrapt_app::modules::directory::writer_for(&w.t.app.platform, "web-analytics");
    let mut tx = Tx::begin(w.t.test.db(), Schema::parse("web").unwrap(), &w.cx)
        .await
        .unwrap();
    writer
        .ensure_person(
            &mut tx,
            &EnsurePerson {
                project: DEFAULT_PROJECT_ID,
                email: email.to_owned(),
                display_name: None,
                policy: CreationPolicy::Always,
                method: AssertionMethod::Form,
                organization: OrganizationLink::None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn purge(w: &W, plugin: &str) {
    force_state(&w.t, plugin, PluginState::Maintenance).await;
    w.t.app
        .platform
        .plugins
        .purge(&w.admin, plugin, plugin)
        .await
        .unwrap();
}

async fn person_sources(w: &W, id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT unnest(sources) FROM directory.person WHERE id = $1 ORDER BY 1")
        .bind(id)
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

/// A plugin's purge removes its ownership for good: an undo after it does not bring the
/// ownership back, from the loser's row or from the survivor's snapshot, so a later purge of the
/// other plugin deletes both people (nothing keeps them).
#[tokio::test]
async fn undo_after_a_source_purge_does_not_restore_its_ownership() {
    let w = world().await;
    let (_, survivor) = w.person("Sam Survivor", "sam@purged-undo.example").await;
    web_asserts(&w, "sam@purged-undo.example").await;
    let (_, loser) = w.person("Lou Loser", "lou@purged-undo.example").await;
    web_asserts(&w, "lou@purged-undo.example").await;
    assert_eq!(person_sources(&w, loser).await, ["crm", "web-analytics"]);

    let done = w
        .merges()
        .merge_person_with(&w.admin, loser, survivor, &from_choices())
        .await
        .unwrap();
    purge(&w, "web-analytics").await;
    w.merges()
        .unmerge(&w.admin, done.merge_record)
        .await
        .unwrap();
    for id in [loser, survivor] {
        assert_eq!(
            person_sources(&w, id).await,
            ["crm"],
            "the purged plugin owns nothing after the undo"
        );
    }

    purge(&w, "crm").await;
    for id in [loser, survivor] {
        assert_eq!(
            w.count(&format!(
                "SELECT count(*) FROM directory.person WHERE id = '{id}'"
            ))
            .await,
            0,
            "nothing keeps the person after the CRM purge"
        );
    }
}
