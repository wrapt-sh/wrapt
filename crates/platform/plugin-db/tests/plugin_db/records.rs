//! Records and links of a plugin, through `wrapt_api_v1`.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::support::*;

#[tokio::test]
async fn a_plugin_adds_records_of_its_own_only() {
    let w = world().await;
    let (a, b, c) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let add = |pool, entity: Value| async move {
        sqlx::query_scalar::<_, Option<i64>>("SELECT wrapt_api_v1.entity_add($1)")
            .bind(entity)
            .fetch_one(pool)
            .await
    };
    let entity = |more: Value| {
        let mut e = json!({"title": "Plan", "visibility": "restricted", "principals": [BOB, ALICE, BOB],
            "data_class": "revenue"});
        e.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        e
    };
    let first = add(&w.notes, entity(json!({"id": a, "prefix": "N"})))
        .await
        .unwrap();
    assert_eq!(first, Some(1));
    let part = add(
        &w.notes,
        entity(json!({"id": b, "parent_id": a, "child_kind": "part"})),
    )
    .await;
    assert_eq!(part.unwrap(), Some(1));
    let external = entity(
        json!({"id": c, "external_key": "notes_ext:7", "module": "notes",
        "entity_type": "page"}),
    );
    assert_eq!(add(&w.notes, external).await.unwrap(), None);
    let rows: Vec<(String, String, Vec<Uuid>, Vec<String>)> = sqlx::query_as(
        "SELECT module, entity_type, acl_principals, data_classes FROM wrapt_api_v1.my_entity ORDER BY id",
    )
    .fetch_all(&w.notes)
    .await
    .unwrap();
    let row = |t: &str| {
        (
            "notes".to_owned(),
            t.to_owned(),
            vec![BOB, ALICE],
            vec!["revenue".to_owned()],
        )
    };
    assert_eq!(rows, [row("note"), row("note_part"), row("page")]);

    // Not with the prefix, the namespace, the name or below the record of another.
    let new = |more: Value| {
        let mut e = entity(more);
        e["id"] = json!(Uuid::now_v7());
        e
    };
    for foreign in [
        json!({"prefix": "N"}),
        json!({"prefix": "TH"}),
        json!({}),
        json!({"external_key": "notes_ext:8", "module": "tasks", "entity_type": "page"}),
        json!({"external_key": "tasks_ext:8", "module": "notes", "entity_type": "page"}),
        json!({"parent_id": a, "child_kind": "part"}),
    ] {
        assert_eq!(
            code(add(&w.tasks, new(foreign.clone())).await),
            REFUSED,
            "{foreign}"
        );
    }
    // A plugin cannot pretend its record to be of another module.
    let id = Uuid::now_v7();
    add(
        &w.tasks,
        entity(json!({"id": id, "prefix": "T", "module": "notes", "entity_type": "note"})),
    )
    .await
    .unwrap();
    let module: String = sqlx::query_scalar("SELECT module FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    assert_eq!(module, "tasks");
}

#[tokio::test]
async fn a_change_of_access_writes_its_event() {
    let w = world().await;
    let id = record(&w.tasks, "T", "Plan").await;
    let set = |patch: Value| {
        sqlx::query_scalar::<_, Vec<Uuid>>("SELECT wrapt_api_v1.entity_set($1, $2, $3)")
            .bind(vec![id])
            .bind(patch)
            .bind(origin())
            .fetch_one(&w.tasks)
    };
    assert!(
        set(json!({"title": "New", "chip_state": "open"}))
            .await
            .unwrap()
            .is_empty()
    );
    let acl = json!({"acl": {"visibility": "restricted", "principals": [BOB], "data_class": null}});
    assert_eq!(set(acl.clone()).await.unwrap(), [id]);
    assert!(set(acl).await.unwrap().is_empty(), "nothing changed");
    let row: (String, Option<String>, String) =
        sqlx::query_as("SELECT title, chip_state, visibility FROM wrapt_api_v1.my_entity")
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(
        row,
        (
            "New".to_owned(),
            Some("open".to_owned()),
            "restricted".to_owned()
        )
    );
    let events = events(&w, "graph.entity.acl_changed").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, id);
    assert_eq!(
        events[0].2,
        json!({"visibility": "restricted", "principals": [BOB], "data_class": null})
    );

    assert_eq!(code(set(json!({"title": ""})).await), "WP422");
    let silent = sqlx::query("SELECT wrapt_api_v1.entity_set($1, $2, $3)")
        .bind(vec![id])
        .bind(json!({"acl": {"visibility": "org", "principals": []}}))
        .bind(json!({"silent": true}))
        .execute(&w.tasks)
        .await;
    assert_eq!(code(silent), "WP422", "a plugin cannot leave an event out");
}

#[tokio::test]
async fn states_follow_their_order_and_a_purge_takes_links_away() {
    let w = world().await;
    let (a, b) = (
        record(&w.tasks, "T", "One").await,
        record(&w.tasks, "T", "Two").await,
    );
    link(
        &w.tasks,
        json!({"from": a, "to": b, "kind": "tasks_blocks", "source": "user"}),
    )
    .await
    .unwrap();
    let state = |to: &'static str| {
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT from_id, to_id FROM wrapt_api_v1.entity_state($1, $2, $3)",
        )
        .bind(vec![a])
        .bind(to)
        .bind(origin())
        .fetch_all(&w.tasks)
    };
    assert_eq!(code(state("purged").await), "WP409", "first into the bin");
    for step in ["archived", "active", "deleted"] {
        assert!(state(step).await.unwrap().is_empty());
    }
    assert_eq!(state("purged").await.unwrap(), [(a, b)]);
    assert_eq!(events(&w, "graph.link.deleted").await.len(), 1);
    assert_eq!(events(&w, "graph.entity.purged").await.len(), 1);
    assert_eq!(code(state("active").await), "WP409");
    let kept: (String, String, Option<i64>) =
        sqlx::query_as("SELECT state, title, number FROM graph.entity WHERE id = $1")
            .bind(a)
            .fetch_one(w.db.admin())
            .await
            .unwrap();
    assert_eq!(
        kept,
        ("purged".to_owned(), String::new(), Some(1)),
        "the key stays taken"
    );
}

pub async fn link(pool: &sqlx::PgPool, link: Value) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT wrapt_api_v1.link_add($1, $2)")
        .bind(link)
        .bind(origin())
        .fetch_one(pool)
        .await
}

#[tokio::test]
async fn links_of_own_and_approved_kinds() {
    let w = world().await;
    let (t, u) = (
        record(&w.tasks, "T", "One").await,
        record(&w.tasks, "T", "Two").await,
    );
    let (n, o) = (
        record(&w.notes, "N", "Secret").await,
        record(&w.notes, "N", "Other").await,
    );
    let l = |from: Uuid, to: Uuid, kind: &str| json!({"from": from, "to": to, "kind": kind, "source": "user"});

    // A task made from a note: an approved kind, from an own record to the record of another.
    let made = link(&w.tasks, l(t, n, "created_from"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        link(&w.tasks, l(t, n, "created_from")).await.unwrap(),
        None,
        "it is there already"
    );
    let created = events(&w, "graph.link.created").await;
    assert_eq!(
        created[0].1,
        json!({"link_id": made, "kind": "created_from", "source": "user",
        "from": {"id": t, "ref": "T-1"}, "to": {"id": n, "ref": "N-1"}})
    );
    // The own record as the target.
    link(&w.tasks, l(n, u, "created_from"))
        .await
        .unwrap()
        .unwrap();
    // Without a direction there is one link, whichever way it is written.
    let (low, high) = (t.min(o), t.max(o));
    link(&w.tasks, l(high, low, "relates_to"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        link(&w.tasks, l(low, high, "relates_to")).await.unwrap(),
        None
    );

    // Not: a kind of another plugin, a shared kind that is not approved, two foreign records.
    assert_eq!(code(link(&w.tasks, l(t, n, "notes_blocks")).await), REFUSED);
    assert_eq!(code(link(&w.tasks, l(t, n, "about")).await), REFUSED);
    assert_eq!(code(link(&w.tasks, l(n, o, "created_from")).await), REFUSED);
    assert_eq!(
        code(link(&w.tasks, l(t, Uuid::now_v7(), "created_from")).await),
        "WP404"
    );
    let mut fk = l(t, n, "created_from");
    fk["source"] = json!("fk:tasks.note");
    assert_eq!(code(link(&w.tasks, fk).await), "WP422");

    // Both ends see the link; nobody sees links that touch none of its records.
    link(&w.notes, l(n, o, "notes_blocks"))
        .await
        .unwrap()
        .unwrap();
    let count = |pool| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM wrapt_api_v1.my_link")
            .fetch_one(pool)
            .await
            .unwrap()
    };
    assert_eq!((count(&w.tasks).await, count(&w.notes).await), (3, 4));

    // Removing: approved kinds with an own end, never a link between two others.
    let foreign: Uuid = sqlx::query_scalar("SELECT id FROM graph.link WHERE kind = 'notes_blocks'")
        .fetch_one(w.db.admin())
        .await
        .unwrap();
    let remove = |id: Uuid| {
        sqlx::query_scalar::<_, Uuid>("SELECT link_id FROM wrapt_api_v1.link_remove($1, $2)")
            .bind(id)
            .bind(origin())
            .fetch_optional(&w.tasks)
    };
    assert_eq!(code(remove(foreign).await), REFUSED);
    assert_eq!(remove(made).await.unwrap(), Some(made));
    assert_eq!(remove(made).await.unwrap(), None);
    let between: Option<Uuid> = sqlx::query_scalar(
        "SELECT wrapt_api_v1.link_remove_between($1, $2, 'relates_to', 'user', '', $3)",
    )
    .bind(high)
    .bind(low)
    .bind(origin())
    .fetch_one(&w.tasks)
    .await
    .unwrap();
    assert!(between.is_some(), "either way round");
}

#[tokio::test]
async fn links_that_follow_a_column_and_a_text() {
    let w = world().await;
    let (t, n, o) = (
        record(&w.tasks, "T", "One").await,
        record(&w.notes, "N", "Secret").await,
        record(&w.notes, "N", "Other").await,
    );
    let follow = |from: Uuid, to: Option<Uuid>| {
        sqlx::query_as::<_, (String, Uuid)>(
            "SELECT op, to_id FROM wrapt_api_v1.link_fk_set($1, $2, 'created_from', 'tasks.note', $3)",
        )
        .bind(from)
        .bind(to)
        .bind(origin())
        .fetch_all(&w.tasks)
    };
    let s = str::to_owned;
    assert_eq!(follow(t, Some(n)).await.unwrap(), [(s("created"), n)]);
    assert_eq!(follow(t, Some(n)).await.unwrap(), []);
    assert_eq!(
        follow(t, Some(o)).await.unwrap(),
        [(s("deleted"), n), (s("created"), o)]
    );
    assert_eq!(follow(t, None).await.unwrap(), [(s("deleted"), o)]);
    assert_eq!(
        code(follow(n, Some(t)).await),
        REFUSED,
        "only from an own record"
    );

    let mention = |from: Uuid, add: Value, remove: Value| {
        sqlx::query_as::<_, (String, Uuid, Uuid)>(
            "SELECT op, link_id, to_id FROM wrapt_api_v1.mention_set($1, 'body', $2, $3, $4)",
        )
        .bind(from)
        .bind(add)
        .bind(remove)
        .bind(origin())
        .fetch_all(&w.tasks)
    };
    let made = mention(
        t,
        json!([{"to": n}, {"to": o, "anchor": {"fragment": "x"}, "anchor_key": "f:x"}]),
        json!([]),
    )
    .await
    .unwrap();
    assert_eq!(made.iter().map(|m| m.2).collect::<Vec<_>>(), [n, o]);
    let gone = mention(t, json!([]), json!([{"id": made[0].1, "to": n}]))
        .await
        .unwrap();
    assert_eq!(gone, [(s("deleted"), made[0].1, n)]);
    assert_eq!(
        code(mention(n, json!([{"to": t}]), json!([])).await),
        REFUSED
    );
    let by_hand = sqlx::query("SELECT wrapt_api_v1.link_remove($1, $2)")
        .bind(made[1].1)
        .bind(origin())
        .execute(&w.tasks)
        .await;
    assert_eq!(code(by_hand), "WP409");

    let people = |id: Uuid, users: Vec<Uuid>| {
        sqlx::query_as::<_, (String, Uuid)>(
            "SELECT op, user_id FROM wrapt_api_v1.user_mention_set($1, 'body', $2, $3)",
        )
        .bind(id)
        .bind(users)
        .bind(origin())
        .fetch_all(&w.tasks)
    };
    assert_eq!(
        people(t, vec![ALICE, BOB]).await.unwrap(),
        [(s("added"), BOB), (s("added"), ALICE)]
    );
    assert_eq!(people(t, vec![BOB]).await.unwrap(), [(s("removed"), ALICE)]);
    assert_eq!(events(&w, "graph.user.mentioned").await.len(), 2);
    assert_eq!(code(people(n, vec![BOB]).await), REFUSED);
}

#[tokio::test]
async fn what_decides_about_access_and_never_a_title() {
    let w = world().await;
    let (t, n) = (
        record(&w.tasks, "T", "One").await,
        record(&w.notes, "N", "Secret").await,
    );
    let found: Vec<(String, Uuid)> =
        sqlx::query_as("SELECT reference, id FROM wrapt_api_v1.source_find($1) ORDER BY 1")
            .bind(vec!["N-1", "T-1", "N-9", "no key"])
            .fetch_all(&w.tasks)
            .await
            .unwrap();
    assert_eq!(found, [("N-1".to_owned(), n), ("T-1".to_owned(), t)]);
    let row: Value =
        sqlx::query_scalar("SELECT to_jsonb(r) FROM wrapt_api_v1.source_resolve($1, 'share') r")
            .bind(vec![n])
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(row["visibility"], "org");
    assert_eq!(row["state"], "active");
    assert!(!row.to_string().contains("Secret"), "{row}");
    let lock = sqlx::query("SELECT * FROM wrapt_api_v1.source_resolve($1, 'update')")
        .bind(vec![n])
        .execute(&w.tasks)
        .await;
    assert_eq!(code(lock), REFUSED);
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM wrapt_api_v1.my_entity")
        .fetch_all(&w.tasks)
        .await
        .unwrap();
    assert_eq!(titles, ["One"]);
}

#[tokio::test]
async fn a_merge_can_be_undone() {
    let w = world().await;
    let (a, b, c) = (
        record(&w.tasks, "T", "One").await,
        record(&w.tasks, "T", "Two").await,
        record(&w.tasks, "T", "Three").await,
    );
    let l = |from: Uuid, to: Uuid| json!({"from": from, "to": to, "kind": "tasks_blocks", "source": "user"});
    let (moved, dropped) = (
        link(&w.tasks, l(a, c)).await.unwrap().unwrap(),
        link(&w.tasks, l(a, b)).await.unwrap().unwrap(),
    );
    let trail: Value = sqlx::query_scalar("SELECT wrapt_api_v1.entity_merge($1, $2, $3)")
        .bind(a)
        .bind(b)
        .bind(origin())
        .fetch_one(&w.tasks)
        .await
        .unwrap();
    assert_eq!(
        trail["repointed"],
        json!([{"id": moved, "from_before": a, "to_before": c, "from_after": b, "to_after": c}])
    );
    assert_eq!(trail["removed_links"][0]["id"], json!(dropped));
    assert_eq!(trail["merged_alias"], "T-1");
    let found: (Uuid, bool, Uuid) =
        sqlx::query_as("SELECT id, via_alias, survivor FROM wrapt_api_v1.source_find('{T-1}')")
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(found, (a, false, b));
    let undone: Value = sqlx::query_scalar(
        "SELECT wrapt_api_v1.entity_unmerge($1, $2, $3, now() + interval '1 day', $4)",
    )
    .bind(a)
    .bind(b)
    .bind(trail)
    .bind(origin())
    .fetch_one(&w.tasks)
    .await
    .unwrap();
    assert_eq!(
        undone,
        json!({"restored_links": [moved], "recreated_links": [dropped], "kept_links": [],
        "kept_deleted": [], "aliases": [], "merged_alias_removed": true})
    );
    let title: String =
        sqlx::query_scalar("SELECT title FROM wrapt_api_v1.my_entity WHERE id = $1")
            .bind(a)
            .fetch_one(&w.tasks)
            .await
            .unwrap();
    assert_eq!(title, "One");
}

async fn merge(pool: &PgPool, loser: Uuid, winner: Uuid) -> Value {
    sqlx::query_scalar("SELECT wrapt_api_v1.entity_merge($1, $2, $3)")
        .bind(loser)
        .bind(winner)
        .bind(origin())
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn unmerge(
    pool: &PgPool,
    loser: Uuid,
    winner: Uuid,
    trail: &Value,
) -> Result<Value, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT wrapt_api_v1.entity_unmerge($1, $2, $3, now() + interval '1 day', $4)",
    )
    .bind(loser)
    .bind(winner)
    .bind(trail)
    .bind(origin())
    .fetch_one(pool)
    .await
}

/// Every link, as the server sees it.
async fn links(w: &World) -> Vec<Value> {
    sqlx::query_scalar("SELECT to_jsonb(l) FROM graph.link l ORDER BY id")
        .fetch_all(w.db.admin())
        .await
        .unwrap()
}

/// The link between two notes that `tasks` must not reach, and the merge of two tasks.
async fn merged_beside_foreign_links(w: &World) -> (Uuid, [Uuid; 3], Uuid, Uuid, Value) {
    let notes = [
        record(&w.notes, "N", "One").await,
        record(&w.notes, "N", "Two").await,
        record(&w.notes, "N", "Three").await,
    ];
    let theirs = link(
        &w.notes,
        json!({"from": notes[0], "to": notes[1], "kind": "notes_blocks", "source": "user"}),
    )
    .await
    .unwrap()
    .unwrap();
    let (a, b) = (
        record(&w.tasks, "T", "One").await,
        record(&w.tasks, "T", "Two").await,
    );
    let trail = merge(&w.tasks, a, b).await;
    (theirs, notes, a, b, trail)
}

#[tokio::test]
async fn an_undo_does_not_move_a_link_between_records_of_another_plugin() {
    let w = world().await;
    let (theirs, notes, a, b, mut trail) = merged_beside_foreign_links(&w).await;
    let before = links(&w).await;
    trail["repointed"] = json!([{"id": theirs, "from_before": notes[0], "to_before": notes[2],
        "from_after": notes[0], "to_after": notes[1]}]);
    assert_eq!(code(unmerge(&w.tasks, a, b, &trail).await), "WP422");
    assert_eq!(links(&w).await, before);
}

#[tokio::test]
async fn an_undo_does_not_bring_back_a_link_that_the_merge_did_not_remove() {
    let w = world().await;
    let (_, notes, a, b, mut trail) = merged_beside_foreign_links(&w).await;
    let before = links(&w).await;
    // Another plugin's kind, and a source that only a column or a text has.
    for (kind, source) in [("notes_blocks", "user"), ("mentions", "mention:body")] {
        trail["removed_links"] = json!([{"id": Uuid::now_v7(), "from_id": notes[0], "to_id": a,
            "kind": kind, "source": source, "anchor": null, "anchor_key": "", "created_by": ALICE,
            "created_via": {}, "created_at": "2026-12-01T08:00:00Z"}]);
        assert_eq!(
            code(unmerge(&w.tasks, a, b, &trail).await),
            "WP422",
            "{kind}"
        );
    }
    assert_eq!(links(&w).await, before);
}

#[tokio::test]
async fn an_undo_takes_only_what_the_merge_returned_and_once() {
    let w = world().await;
    let mut ids = Vec::new();
    for title in ["One", "Two", "Three", "Before"] {
        ids.push(record(&w.tasks, "T", title).await);
    }
    let [a, b, c, z] = ids[..] else {
        unreachable!()
    };
    let l = |from: Uuid, to: Uuid| json!({"from": from, "to": to, "kind": "tasks_blocks", "source": "user"});
    link(&w.tasks, l(a, c)).await.unwrap().unwrap();
    link(&w.tasks, l(a, b)).await.unwrap().unwrap();
    merge(&w.tasks, z, a).await;
    let trail = merge(&w.tasks, a, b).await;
    assert_eq!(trail["moved_aliases"], json!(["T-4"]));
    assert_eq!(trail["redirected"], json!([z]));

    for (at, value) in [
        ("/repointed", json!([])),
        ("/repointed/0/to_before", json!(b)),
        ("/removed_links", json!([])),
        ("/removed_links/0/id", json!(Uuid::now_v7())),
        ("/removed_links/0/kind", json!("relates_to")),
        ("/removed_links/0/created_by", json!(BOB)),
        ("/removed_links/0/created_at", json!("2026-12-01T08:00:00Z")),
        ("/moved_aliases", json!([])),
        ("/merged_alias", json!("T-4")),
        ("/redirected", json!([])),
    ] {
        let mut changed = trail.clone();
        *changed.pointer_mut(at).unwrap() = value;
        assert_eq!(
            code(unmerge(&w.tasks, a, b, &changed).await),
            "WP422",
            "{at}"
        );
    }
    // The same moment written another way, another order of the keys and what the merge only
    // tells are no change.
    let mut same = trail.clone();
    let at: String = same["removed_links"][0]["created_at"]
        .as_str()
        .unwrap()
        .replace('Z', "+00:00");
    same["removed_links"][0]["created_at"] = json!(at);
    same["loser_title"] = json!("Renamed");
    same.as_object_mut().unwrap().remove("derived");
    unmerge(&w.tasks, a, b, &same).await.unwrap();
    // The record of the first merge does not undo a second one.
    assert_eq!(code(unmerge(&w.tasks, a, b, &trail).await), "WP409");
    link(&w.tasks, l(b, a)).await.unwrap().unwrap();
    merge(&w.tasks, a, b).await;
    assert_eq!(code(unmerge(&w.tasks, a, b, &trail).await), "WP422");
}

#[tokio::test]
async fn only_the_server_undoes_a_merge_it_has_no_record_of() {
    let w = world().await;
    let (_, _, a, b, trail) = merged_beside_foreign_links(&w).await;
    // As a merge made before the server kept a record of it.
    sqlx::query("DELETE FROM wrapt_foundation_v1.merged")
        .execute(w.db.admin())
        .await
        .unwrap();
    assert_eq!(code(unmerge(&w.tasks, a, b, &trail).await), "WP409");
    unmerge(w.db.admin(), a, b, &trail).await.unwrap();
}

#[tokio::test]
async fn a_purge_forgets_what_a_merge_did() {
    let w = world().await;
    let kept = || {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM wrapt_foundation_v1.merged")
            .fetch_one(w.db.admin())
    };
    for (gone, state) in [(0, "erased"), (1, "erased"), (1, "purged")] {
        let pair = [
            record(&w.tasks, "T", "One").await,
            record(&w.tasks, "T", "Two").await,
        ];
        merge(&w.tasks, pair[0], pair[1]).await;
        assert_eq!(kept().await.unwrap(), 1);
        for step in ["deleted", state] {
            if (step, state) == ("deleted", "erased") {
                continue;
            }
            sqlx::query("SELECT count(*) FROM wrapt_api_v1.entity_state(ARRAY[$1], $2, $3)")
                .bind(pair[gone])
                .bind(step)
                .bind(origin())
                .execute(&w.tasks)
                .await
                .unwrap();
        }
        assert_eq!(kept().await.unwrap(), 0, "{gone} {state}");
    }
}

#[tokio::test]
async fn ids_of_one_transaction_are_in_order() {
    let w = world().await;
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT wrapt_foundation_v1.next_id() FROM generate_series(1, 5000)")
            .fetch_all(w.db.admin())
            .await
            .unwrap();
    assert!(ids.windows(2).all(|p| p[0] < p[1]));
    assert!(
        ids.iter()
            .all(|i| i.get_version_num() == 7 && i.get_variant() == uuid::Variant::RFC4122)
    );
}
