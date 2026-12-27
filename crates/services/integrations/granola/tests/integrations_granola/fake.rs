//! The fake Granola API against the shapes the official docs describe (D10): filters, paging,
//! `404`, `413`, `401`, the scenario switches and the request log.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use reqwest::header::HeaderMap;
use serde_json::Value;
use wrapt_core::time::Timestamp;
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};

struct Reply {
    status: u16,
    headers: HeaderMap,
    body: Value,
}

fn http() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::new()
}

async fn get_with(fake: &FakeGranola, key: &str, path: &str) -> Reply {
    let url = format!("{}{path}", fake.base_url().as_str().trim_end_matches('/'));
    let response = http()
        .get(url)
        .bearer_auth(key)
        .send()
        .await
        .expect("loopback request");
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let body = response.json().await.unwrap_or(Value::Null);
    Reply {
        status,
        headers,
        body,
    }
}

async fn get(fake: &FakeGranola, path: &str) -> Reply {
    get_with(fake, &fake.api_key(), path).await
}

async fn start() -> FakeGranola {
    FakeGranola::start(Fixtures::load_default()).await
}

fn note_ids(reply: &Reply) -> Vec<String> {
    reply.body["notes"]
        .as_array()
        .expect("notes array")
        .iter()
        .map(|n| n["id"].as_str().unwrap().to_owned())
        .collect()
}

/// Every id the listing returns, following cursors with `page_size`.
async fn list_all(fake: &FakeGranola, query: &str, page_size: u32) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut path = format!("/v1/notes?page_size={page_size}");
        if !query.is_empty() {
            path.push('&');
            path.push_str(query);
        }
        if let Some(c) = &cursor {
            path.push_str(&format!("&cursor={c}"));
        }
        let reply = get(fake, &path).await;
        assert_eq!(reply.status, 200, "{:?}", reply.body);
        ids.extend(note_ids(&reply));
        if reply.body["hasMore"].as_bool().unwrap() {
            cursor = Some(reply.body["cursor"].as_str().expect("cursor").to_owned());
        } else {
            assert!(reply.body["cursor"].is_null());
            return ids;
        }
    }
    panic!("listing did not end");
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[tokio::test]
async fn listing_is_ordered_summarised_only_and_paged() {
    let fake = start().await;
    let all = list_all(&fake, "", 30).await;
    assert_eq!(all.len(), 16, "17 fixture notes, one unsummarised");
    assert!(!all.contains(&ids::UNSUMMARISED_NOTE.to_owned()));
    assert_eq!(all.first().map(String::as_str), Some(ids::LATE_40));
    assert_eq!(all.last().map(String::as_str), Some(ids::RESTRICTED_NOTE));
    // Paging with a small page returns the same notes in the same order, with no repeats.
    assert_eq!(list_all(&fake, "", 1).await, all);
    assert_eq!(list_all(&fake, "", 5).await, all);
    // The default page size is 10.
    let first = get(&fake, "/v1/notes").await;
    assert_eq!(note_ids(&first).len(), 10);
    assert_eq!(first.body["hasMore"], true);
    let last_page = get(
        &fake,
        &format!(
            "/v1/notes?page_size=30&cursor={}",
            first.body["cursor"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(note_ids(&last_page).len(), 6);
    assert_eq!(last_page.body["hasMore"], false);
    // The summary shape: id, object, title, owner, timestamps.
    let n = &first.body["notes"][0];
    assert_eq!(n["object"], "note");
    assert!(n["owner"]["email"].as_str().unwrap().ends_with(".example"));
    assert!(n["created_at"].is_string() && n["updated_at"].is_string());
    assert!(n["deleted_at"].is_null());
}

#[tokio::test]
async fn page_size_outside_one_to_thirty_is_400() {
    let fake = start().await;
    for bad in ["0", "31", "abc"] {
        let r = get(&fake, &format!("/v1/notes?page_size={bad}")).await;
        assert_eq!(r.status, 400, "page_size={bad}");
    }
    assert_eq!(
        get(&fake, "/v1/notes?cursor=not-a-cursor").await.status,
        400
    );
    assert_eq!(get(&fake, "/v1/folders?page_size=31").await.status, 400);
    let id = ids::LONG_NOTE;
    assert_eq!(
        get(&fake, &format!("/v1/notes/{id}/transcript?page_size=101"))
            .await
            .status,
        400
    );
}

#[tokio::test]
async fn date_filters_apply() {
    let fake = start().await;
    let after = list_all(&fake, "created_after=2026-10-22", 30).await;
    assert_eq!(
        after,
        vec![ids::IOS_NOTE, ids::MARKETING_NOTE, ids::RESTRICTED_NOTE]
    );
    let before = list_all(&fake, "created_before=2026-10-13T00:00:00Z", 30).await;
    assert_eq!(before, vec![ids::LATE_40, ids::LATE_20, ids::WEEKLY_1]);
    let updated = list_all(&fake, "updated_after=2026-10-24T00:00:00Z", 30).await;
    assert_eq!(updated, vec![ids::RESTRICTED_NOTE]);
    let window = list_all(
        &fake,
        "created_after=2026-10-16T00:00:00Z&created_before=2026-10-18T00:00:00Z",
        30,
    )
    .await;
    assert_eq!(
        window,
        vec![ids::CONTOSO_1, ids::CONTOSO_DEMO_A, ids::CONTOSO_DEMO_B]
    );
    assert_eq!(
        get(&fake, "/v1/notes?created_after=yesterday").await.status,
        400
    );
}

#[tokio::test]
async fn folder_filter_includes_subfolders_and_excludes_the_restricted_space() {
    let fake = start().await;
    let wrapt = list_all(&fake, &format!("folder_id={}", ids::WRAPT_FOLDER), 30).await;
    assert_eq!(wrapt.len(), 13);
    assert!(wrapt.contains(&ids::SUBFOLDER_NOTE.to_owned()));
    assert!(!wrapt.contains(&ids::RESTRICTED_NOTE.to_owned()));
    assert!(!wrapt.contains(&ids::MARKETING_NOTE.to_owned()));
    assert!(!wrapt.contains(&ids::NO_FOLDER_NOTE.to_owned()));
    assert!(!wrapt.contains(&ids::UNSUMMARISED_NOTE.to_owned()));
    let sub = list_all(&fake, &format!("folder_id={}", ids::SUBFOLDER), 30).await;
    assert_eq!(sub.len(), 5);
    assert!(sub.contains(&ids::SUBFOLDER_NOTE.to_owned()));
    let restricted = list_all(&fake, &format!("folder_id={}", ids::RESTRICTED_FOLDER), 30).await;
    assert_eq!(restricted, vec![ids::RESTRICTED_NOTE]);
    assert!(
        list_all(&fake, "folder_id=fol_doesnotexist00", 30)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn space_filter_applies() {
    let fake = start().await;
    let restricted = list_all(&fake, &format!("space_id={}", ids::RESTRICTED_SPACE), 30).await;
    assert_eq!(restricted, vec![ids::RESTRICTED_NOTE]);
    let main = list_all(&fake, &format!("space_id={}", ids::MAIN_SPACE), 30).await;
    assert_eq!(main.len(), 14);
}

#[tokio::test]
async fn get_note_shapes_404_and_413() {
    let fake = start().await;
    let plain = get(&fake, &format!("/v1/notes/{}", ids::WEEKLY_1)).await;
    assert_eq!(plain.status, 200);
    let n = &plain.body;
    assert_eq!(n["id"], ids::WEEKLY_1);
    assert!(n["web_url"].as_str().unwrap().starts_with("https://"));
    assert!(n["calendar_event"]["invitees"][0]["email"].is_string());
    assert!(n["summary_text"].is_string());
    assert!(n["folder_membership"][0]["id"].is_string());
    assert!(n["transcript"].is_null(), "no transcript without include");

    let with = get(
        &fake,
        &format!("/v1/notes/{}?include=transcript", ids::WEEKLY_1),
    )
    .await;
    assert_eq!(with.status, 200);
    assert_eq!(with.body["transcript"].as_array().unwrap().len(), 6);
    assert_eq!(
        with.body["transcript"][0]["speaker"]["source"],
        "microphone"
    );

    assert_eq!(get(&fake, "/v1/notes/not_unknown0000000").await.status, 404);
    assert_eq!(
        get(&fake, &format!("/v1/notes/{}", ids::UNSUMMARISED_NOTE))
            .await
            .status,
        404
    );
    // Above the threshold the inline transcript is refused; without it the note is served.
    let big = get(
        &fake,
        &format!("/v1/notes/{}?include=transcript", ids::LONG_NOTE),
    )
    .await;
    assert_eq!(big.status, 413);
    let meta = get(&fake, &format!("/v1/notes/{}", ids::LONG_NOTE)).await;
    assert_eq!(meta.status, 200);
}

#[tokio::test]
async fn the_wire_note_carries_private_fields_the_model_must_drop() {
    let fake = start().await;
    let r = get(&fake, &format!("/v1/notes/{}", ids::PRIVATE_FIELDS_NOTE)).await;
    assert_eq!(r.status, 200);
    assert!(
        r.body["private_notes_text"]
            .as_str()
            .unwrap()
            .contains("PRIVATE-NOTE-TEXT")
    );
    assert!(r.body["private_notes_markdown"].is_string());
    assert_eq!(r.body["attachments"][0]["type"], "photo");
}

#[tokio::test]
async fn transcript_pages_in_order() {
    let fake = start().await;
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    let mut starts: Vec<String> = Vec::new();
    loop {
        let mut path = format!("/v1/notes/{}/transcript", ids::LONG_NOTE);
        if let Some(c) = &cursor {
            path.push_str(&format!("?cursor={c}"));
        }
        let r = get(&fake, &path).await;
        assert_eq!(r.status, 200);
        pages += 1;
        for item in r.body["transcript"].as_array().unwrap() {
            starts.push(item["start_time"].as_str().unwrap().to_owned());
        }
        if r.body["hasMore"].as_bool().unwrap() {
            cursor = Some(r.body["cursor"].as_str().unwrap().to_owned());
        } else {
            break;
        }
    }
    assert_eq!((pages, starts.len()), (9, 450), "default page size is 50");
    let mut sorted = starts.clone();
    sorted.sort();
    assert_eq!(starts, sorted);
    sorted.dedup();
    assert_eq!(sorted.len(), 450, "deterministic, distinct lines");
    let big = get(
        &fake,
        &format!("/v1/notes/{}/transcript?page_size=100", ids::LONG_NOTE),
    )
    .await;
    assert_eq!(big.body["transcript"].as_array().unwrap().len(), 100);
    assert_eq!(
        get(
            &fake,
            &format!("/v1/notes/{}/transcript", ids::UNSUMMARISED_NOTE)
        )
        .await
        .status,
        404
    );
}

#[tokio::test]
async fn fixtures_cover_the_speaker_cases() {
    let fake = start().await;
    let ios = get(
        &fake,
        &format!("/v1/notes/{}?include=transcript", ids::IOS_NOTE),
    )
    .await;
    let labels: std::collections::BTreeSet<_> = ios.body["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| {
            l["speaker"]["diarization_label"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(labels.len(), 2);
    assert!(labels.contains("Speaker A") && labels.contains("Speaker B"));
    for l in ios.body["transcript"].as_array().unwrap() {
        assert_eq!(l["speaker"]["source"], "microphone");
        assert!(l["speaker"]["attribution"].is_null());
    }
    let named = get(
        &fake,
        &format!("/v1/notes/{}?include=transcript", ids::NAMED_NOTE),
    )
    .await;
    for l in named.body["transcript"].as_array().unwrap() {
        if l["speaker"]["attribution"] == "them" {
            assert!(l["speaker"]["name"].is_string());
        }
    }
    let a = get(&fake, &format!("/v1/notes/{}", ids::CONTOSO_DEMO_A)).await;
    let b = get(&fake, &format!("/v1/notes/{}", ids::CONTOSO_DEMO_B)).await;
    assert_eq!(
        a.body["calendar_event"]["calendar_event_id"],
        b.body["calendar_event"]["calendar_event_id"]
    );
    assert!(
        get(&fake, &format!("/v1/notes/{}", ids::ADHOC_NOTE))
            .await
            .body["calendar_event"]
            .is_null()
    );
}

#[tokio::test]
async fn folders_page() {
    let fake = start().await;
    let r = get(&fake, "/v1/folders?page_size=3").await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["folders"].as_array().unwrap().len(), 3);
    assert_eq!(r.body["hasMore"], true);
    let r2 = get(
        &fake,
        &format!(
            "/v1/folders?page_size=3&cursor={}",
            r.body["cursor"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(r2.body["folders"].as_array().unwrap().len(), 1);
    assert_eq!(r2.body["hasMore"], false);
    let sub = r.body["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["id"] == ids::SUBFOLDER)
        .expect("subfolder listed");
    assert_eq!(sub["parent_folder_id"], ids::WRAPT_FOLDER);
    assert_eq!(sub["space_id"], ids::MAIN_SPACE);
}

#[tokio::test]
async fn bad_key_and_revoked_key_are_401() {
    let fake = start().await;
    assert_eq!(get_with(&fake, "grn_wrong", "/v1/notes").await.status, 401);
    let key = fake.api_key();
    assert_eq!(get_with(&fake, &key, "/v1/notes").await.status, 200);
    fake.revoke_key();
    assert_eq!(get_with(&fake, &key, "/v1/notes").await.status, 401);
    assert_eq!(get_with(&fake, &key, "/v1/folders").await.status, 401);
}

#[tokio::test]
async fn rotate_key_replaces_the_accepted_key() {
    let fake = start().await;
    let old = fake.api_key();
    fake.rotate_key("grn_rotated_example");
    assert_eq!(get_with(&fake, &old, "/v1/notes").await.status, 401);
    assert_eq!(
        get_with(&fake, "grn_rotated_example", "/v1/notes")
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn rate_limit_next_with_and_without_retry_after() {
    let fake = start().await;
    fake.rate_limit_next(2, Some(7));
    let r = get(&fake, "/v1/notes").await;
    assert_eq!(r.status, 429);
    assert_eq!(r.headers.get("retry-after").unwrap(), "7");
    assert_eq!(get(&fake, "/v1/notes").await.status, 429);
    assert_eq!(get(&fake, "/v1/notes").await.status, 200);
    fake.rate_limit_next(1, None);
    let r = get(&fake, "/v1/notes").await;
    assert_eq!(r.status, 429);
    assert!(r.headers.get("retry-after").is_none());
    assert_eq!(get(&fake, "/v1/notes").await.status, 200);
}

#[tokio::test]
async fn fail_next_answers_the_status_then_recovers() {
    let fake = start().await;
    fake.fail_next(2, 503);
    assert_eq!(get(&fake, "/v1/notes").await.status, 503);
    assert_eq!(get(&fake, "/v1/folders").await.status, 503);
    assert_eq!(get(&fake, "/v1/notes").await.status, 200);
}

#[tokio::test]
async fn share_late_hides_the_note_until_the_clock_passes() {
    let fake = start().await;
    assert_eq!(fake.now(), ts("2026-10-26T12:00:00Z"));
    assert_eq!(fake.days_ago(20), ts("2026-10-06T12:00:00Z"));
    let shared_at = ts("2026-10-26T13:00:00Z");
    fake.share_late(ids::LATE_20, shared_at);
    let hidden = list_all(&fake, "", 30).await;
    assert!(!hidden.contains(&ids::LATE_20.to_owned()));
    assert_eq!(hidden.len(), 15);
    assert_eq!(
        get(&fake, &format!("/v1/notes/{}", ids::LATE_20))
            .await
            .status,
        404
    );

    fake.set_now(shared_at);
    let shown = get(&fake, "/v1/notes?created_before=2026-10-07").await;
    assert!(note_ids(&shown).contains(&ids::LATE_20.to_owned()));
    // The note kept its old updated_at, so a poll by updated_at never sees it.
    let entry = shown.body["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == ids::LATE_20)
        .unwrap();
    assert_eq!(entry["updated_at"], "2026-10-06T10:50:00Z");
    assert!(
        !list_all(&fake, "updated_after=2026-10-25T00:00:00Z", 30)
            .await
            .contains(&ids::LATE_20.to_owned())
    );
    assert_eq!(
        get(&fake, &format!("/v1/notes/{}", ids::LATE_20))
            .await
            .status,
        200
    );
}

#[tokio::test]
async fn edit_bumps_updated_at() {
    let fake = start().await;
    let at = ts("2026-10-26T11:30:00Z");
    fake.edit(ids::WEEKLY_1, at);
    let ids_after = list_all(&fake, "updated_after=2026-10-26T00:00:00Z", 30).await;
    assert_eq!(ids_after, vec![ids::WEEKLY_1]);
    let n = get(&fake, &format!("/v1/notes/{}", ids::WEEKLY_1)).await;
    assert_eq!(n.body["updated_at"], "2026-10-26T11:30:00Z");
}

#[tokio::test]
async fn add_note_and_remove_folder() {
    let fake = start().await;
    let mut wire = fake.wire_note(ids::ADHOC_NOTE).expect("fixture note");
    wire["id"] = Value::from("not_addedlater001");
    wire["created_at"] = Value::from("2026-10-26T10:00:00Z");
    wire["updated_at"] = Value::from("2026-10-26T10:30:00Z");
    fake.add_note(wire);
    let found = list_all(&fake, &format!("folder_id={}", ids::WRAPT_FOLDER), 30).await;
    assert_eq!(found.last().map(String::as_str), Some("not_addedlater001"));
    assert_eq!(get(&fake, "/v1/notes/not_addedlater001").await.status, 200);

    fake.remove_folder(ids::WRAPT_FOLDER);
    let folders = get(&fake, "/v1/folders?page_size=30").await;
    assert!(
        folders.body["folders"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["id"] != ids::WRAPT_FOLDER)
    );
    assert!(
        list_all(&fake, &format!("folder_id={}", ids::WRAPT_FOLDER), 30)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn the_request_log_records_method_path_and_query() {
    let fake = start().await;
    get(&fake, "/v1/notes?page_size=2&folder_id=fol_x").await;
    get_with(&fake, "bad", "/v1/folders").await;
    let log = fake.requests();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].method, "GET");
    assert_eq!(log[0].path, "/v1/notes");
    assert_eq!(log[0].param("page_size"), Some("2"));
    assert_eq!(log[0].param("folder_id"), Some("fol_x"));
    assert_eq!(log[1].path, "/v1/folders");
    fake.clear_requests();
    assert!(fake.requests().is_empty());
}

#[tokio::test]
async fn stopping_frees_the_port() {
    let fake = start().await;
    let url = fake.base_url();
    fake.stop().await;
    let err = http().get(format!("{url}v1/notes")).send().await;
    assert!(err.is_err());
}

#[tokio::test]
async fn fake_granola_notes_is_folder_scoped_like_the_real_one() {
    use wrapt_core::time::SystemClock;
    use wrapt_integrations_api::domain::GranolaNotes;
    use wrapt_integrations_api::granola::GranolaNoteRead;
    use wrapt_integrations_granola::fake::FakeGranolaNotes;

    let cx = wrapt_core::Ctx::system("test", std::sync::Arc::new(SystemClock));
    let notes = FakeGranolaNotes::new(Fixtures::load_default(), ids::WRAPT_FOLDER);
    let GranolaNoteRead::Found(n) = notes.note(&cx, ids::NORTHWIND_1).await.unwrap() else {
        panic!("a note in a subfolder is found");
    };
    assert_eq!(n.transcript.len(), 6);
    assert_eq!(n.folders.len(), 2);
    for id in [
        ids::RESTRICTED_NOTE,
        ids::MARKETING_NOTE,
        ids::UNSUMMARISED_NOTE,
        "not_unknown0000000",
    ] {
        assert_eq!(
            notes.note(&cx, id).await.unwrap(),
            GranolaNoteRead::NotFound,
            "{id}"
        );
    }
    let off = FakeGranolaNotes::unconfigured();
    assert_eq!(
        off.note(&cx, ids::WEEKLY_1).await.unwrap(),
        GranolaNoteRead::NotConfigured
    );
}
