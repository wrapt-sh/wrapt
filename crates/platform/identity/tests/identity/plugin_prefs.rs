//! Per-person plugin preferences (PL2 T1, ADR-0115): `identity.plugin_prefs`, its store functions
//! and its C15 functions. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{Fixture, MAYA, TOM, fixture, member_cx, seeds};
use wrapt_core::privacy::DoneKind;
use wrapt_identity::IdentityError;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

#[tokio::test]
async fn a_value_round_trips_and_is_replaced_by_the_next_put() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    assert!(
        f.identity
            .plugin_prefs_list(&cx, "notes")
            .await
            .unwrap()
            .is_empty()
    );
    let put = f
        .identity
        .plugin_pref_put(&cx, "notes", "sidebar.width", json!({"px": 280}))
        .await
        .unwrap();
    assert_eq!(put.key, "sidebar.width");
    assert_eq!(put.value, json!({"px": 280}));
    f.identity
        .plugin_pref_put(&cx, "notes", "sidebar.width", json!(300))
        .await
        .unwrap();
    f.identity
        .plugin_pref_put(&cx, "notes", "a", json!(null))
        .await
        .unwrap();
    let list = f.identity.plugin_prefs_list(&cx, "notes").await.unwrap();
    let keys: Vec<_> = list.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(keys, ["a", "sidebar.width"]);
    assert_eq!(list[1].value, json!(300));
    // Another plugin's keys are separate.
    assert!(
        f.identity
            .plugin_prefs_list(&cx, "tasks")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn people_never_see_or_change_each_others_rows() {
    let f = seeded().await;
    let (tom, maya) = (member_cx(&f, TOM), member_cx(&f, MAYA));
    f.identity
        .plugin_pref_put(&tom, "notes", "k", json!("tom"))
        .await
        .unwrap();
    f.identity
        .plugin_pref_put(&maya, "notes", "k", json!("maya"))
        .await
        .unwrap();
    assert_eq!(
        f.identity.plugin_prefs_list(&tom, "notes").await.unwrap()[0].value,
        json!("tom")
    );
    assert_eq!(
        f.identity.plugin_prefs_list(&maya, "notes").await.unwrap()[0].value,
        json!("maya")
    );
    assert!(
        f.identity
            .plugin_pref_delete(&tom, "notes", "k")
            .await
            .unwrap()
    );
    assert!(
        !f.identity
            .plugin_pref_delete(&tom, "notes", "k")
            .await
            .unwrap()
    );
    assert_eq!(
        f.identity
            .plugin_prefs_list(&maya, "notes")
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn keys_and_value_size_are_validated() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    for bad in ["", "Upper", "has space", "slash/x", &"a".repeat(65)] {
        let e = f
            .identity
            .plugin_pref_put(&cx, "notes", bad, json!(1))
            .await
            .unwrap_err();
        assert!(matches!(e, IdentityError::Invalid(_)), "{bad}: {e:?}");
    }
    for ok in ["a", "a-b_c.d9", &"a".repeat(64)] {
        f.identity
            .plugin_pref_put(&cx, "notes", ok, json!(1))
            .await
            .unwrap();
    }
    // 16 KiB is the most a value may serialize to.
    let fits = json!("x".repeat(16 * 1024 - 2));
    f.identity
        .plugin_pref_put(&cx, "notes", "big", fits)
        .await
        .unwrap();
    let over = json!("x".repeat(16 * 1024 - 1));
    let e = f
        .identity
        .plugin_pref_put(&cx, "notes", "big", over)
        .await
        .unwrap_err();
    assert!(matches!(e, IdentityError::Invalid(_)), "{e:?}");
}

#[tokio::test]
async fn find_export_and_erase_cover_the_rows() {
    let f = seeded().await;
    let (tom, maya) = (member_cx(&f, TOM), member_cx(&f, MAYA));
    f.identity
        .plugin_pref_put(&tom, "notes", "k1", json!(1))
        .await
        .unwrap();
    f.identity
        .plugin_pref_put(&tom, "tasks", "k2", json!({"v": 2}))
        .await
        .unwrap();
    f.identity
        .plugin_pref_put(&maya, "notes", "k1", json!(3))
        .await
        .unwrap();
    let ids = [TOM.as_uuid()];

    let found = f.identity.privacy_find(&ids, &[]).await.unwrap();
    assert!(
        found
            .iter()
            .any(|x| x.store == "identity.plugin_prefs" && x.count == 2)
    );

    let sections = f.identity.privacy_export(&ids, &[]).await.unwrap();
    let s = sections
        .iter()
        .find(|s| s.store == "identity.plugin_prefs")
        .expect("section");
    assert_eq!(s.rows.len(), 2);
    let text = s
        .rows
        .iter()
        .map(|r| r.data.to_string())
        .collect::<String>();
    assert!(
        text.contains("\"plugin_id\":\"notes\"") && text.contains("k2"),
        "{text}"
    );

    let done = f
        .identity
        .privacy_erase(&ids, &[], &[], &|_: &str| None)
        .await
        .unwrap();
    let n: u64 = done
        .iter()
        .filter(|d| d.store == "identity.plugin_prefs" && d.kind == DoneKind::Deleted)
        .map(|d| d.count)
        .sum();
    assert_eq!(n, 2);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.plugin_prefs")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 1, "Maya's row stays");
}
