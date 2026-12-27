//! The Sent list: keyset paging, filters, the caller's own rows, administrators' `all` (audited),
//! and one message. No body text is ever returned.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;

use crate::api_outreach::client::{MESSAGE, MESSAGES, body, key, world};
use crate::support::{MAYA, TOM};

/// A sent row of `user`, created `age` seconds after the epoch of the test clock.
async fn insert(
    w: &crate::api_outreach::client::World,
    user: UserId,
    source: Option<(&str, &str)>,
    seconds: i64,
) -> Uuid {
    let id = Uuid::now_v7();
    let at = wrapt_core::time::Clock::now(&*w.api.t.clock)
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(seconds))
        .unwrap();
    sqlx::query(
        "INSERT INTO outreach.send_request (id, sender_user_id, idempotency_key, request_fingerprint, \
         to_addrs, subject, status, source_kind, source_ref, sender_name, sender_address, created_at, \
         updated_at, sent_at, project_id) \
         VALUES ($1, $2, $3, 'f', ARRAY['ana@acme.example'], 'Seeded', 'sent', $4, $5, 'Fictional', \
         'seed@wrapt.example', $6, $6, $6, '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(user.as_uuid())
    .bind(format!("seed:{id}"))
    .bind(source.map(|s| s.0))
    .bind(source.map(|s| s.1))
    .bind(wrapt_core::Timestamp::from_jiff(at))
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    id
}

fn ids(r: &crate::api_outreach::client::Reply) -> Vec<String> {
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_list_pages_by_keyset_newest_first_without_gaps_or_repeats() {
    let w = world().await;
    let mut seeded = Vec::new();
    for n in 1..=5 {
        seeded.push(insert(&w, TOM, None, n).await.to_string());
    }
    // Two rows with the same instant order by id.
    let a = insert(&w, TOM, None, 10).await;
    let b = insert(&w, TOM, None, 10).await;
    let mut expected = vec![b.to_string(), a.to_string()];
    expected.extend(seeded.iter().rev().cloned());

    let mut seen = Vec::new();
    let mut uri = format!("{MESSAGES}?limit=3");
    loop {
        let page = w.get(&w.api.tom, &uri, MESSAGES).await;
        assert_eq!(page.status, 200, "{}", page.show());
        seen.extend(ids(&page));
        match page.body["next_cursor"].as_str() {
            Some(cursor) => uri = format!("{MESSAGES}?limit=3&cursor={cursor}"),
            None => break,
        }
    }
    assert_eq!(seen, expected);
}

#[tokio::test]
async fn filters_narrow_by_source_and_a_person_lists_only_their_own() {
    let w = world().await;
    let m1 = insert(&w, TOM, Some(("meeting", "M-1")), 1).await;
    let m2 = insert(&w, TOM, Some(("meeting", "M-2")), 2).await;
    insert(&w, TOM, Some(("crm_company", "C-1")), 3).await;
    insert(&w, MAYA, Some(("meeting", "M-1")), 4).await;

    let r = w
        .get(
            &w.api.tom,
            &format!("{MESSAGES}?source_kind=meeting"),
            MESSAGES,
        )
        .await;
    assert_eq!(
        ids(&r),
        vec![m2.to_string(), m1.to_string()],
        "{}",
        r.show()
    );
    let r = w
        .get(
            &w.api.tom,
            &format!("{MESSAGES}?source_kind=meeting&source_ref=M-1"),
            MESSAGES,
        )
        .await;
    assert_eq!(ids(&r), vec![m1.to_string()]);
    let all = w.get(&w.api.tom, MESSAGES, MESSAGES).await;
    assert_eq!(ids(&all).len(), 3, "Maya's row is not Tom's");

    let bad = w
        .get(
            &w.api.tom,
            &format!("{MESSAGES}?source_kind=bogus"),
            MESSAGES,
        )
        .await;
    assert_eq!((bad.status, bad.code()), (400, "invalid_query"));
    let bad = w
        .get(&w.api.tom, &format!("{MESSAGES}?limit=0"), MESSAGES)
        .await;
    assert_eq!(bad.status, 400);
    let bad = w
        .get(&w.api.tom, &format!("{MESSAGES}?cursor=nope"), MESSAGES)
        .await;
    assert_eq!((bad.status, bad.code()), (400, "invalid_query"));
}

#[tokio::test]
async fn administrators_pass_all_and_it_is_audited_others_are_forbidden() {
    let w = world().await;
    insert(&w, TOM, None, 1).await;
    insert(&w, MAYA, None, 2).await;
    let denied = w
        .get(&w.api.tom, &format!("{MESSAGES}?all=true"), MESSAGES)
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    assert!(w.audit("outreach.messages.read_all").await.is_empty());
    let r = w
        .get(&w.api.maya, &format!("{MESSAGES}?all=true"), MESSAGES)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(ids(&r).len(), 2);
    assert_eq!(w.audit("outreach.messages.read_all").await.len(), 1);
}

#[tokio::test]
async fn one_message_is_the_senders_or_an_administrators_and_never_has_a_body() {
    let w = world().await;
    let sent = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(sent.status, 201);
    let id = sent.body["id"].as_str().unwrap().to_owned();
    let uri = format!("{MESSAGES}/{id}");
    let own = w.get(&w.api.tom, &uri, MESSAGE).await;
    assert_eq!(own.status, 200, "{}", own.show());
    assert_eq!(own.body, sent.body);
    assert!(own.body.get("body_md").is_none());
    // Another member: not found. An administrator: allowed and audited.
    let other = wrapt_core::id::UserId::from_uuid(Uuid::now_v7());
    let _ = other;
    let admin = w.get(&w.api.maya, &uri, MESSAGE).await;
    assert_eq!(admin.status, 200, "{}", admin.show());
    assert_eq!(w.audit("outreach.message.read_other").await.len(), 1);
    let m = insert(&w, MAYA, None, 5).await;
    let hidden = w.get(&w.api.tom, &format!("{MESSAGES}/{m}"), MESSAGE).await;
    assert_eq!(hidden.status, 404, "{}", hidden.show());
    let missing = w
        .get(
            &w.api.tom,
            &format!("{MESSAGES}/{}", Uuid::now_v7()),
            MESSAGE,
        )
        .await;
    assert_eq!(missing.status, 404);
    let _ = json!(null);
}
