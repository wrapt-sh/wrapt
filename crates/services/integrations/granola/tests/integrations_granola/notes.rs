//! `GranolaNotes` (ADR-0047 section 5): the full note for the Meetings module.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use support::Rig;
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::domain::GranolaNotes;
use wrapt_integrations_api::granola::{GranolaNote, GranolaNoteRead, SpeakerSource};
use wrapt_integrations_granola::fake::{FakeGranolaNotes, Fixtures, ids};
use wrapt_integrations_granola::{GranolaConnector, ReadLimits};

async fn found(rig: &Rig, id: &str) -> GranolaNote {
    match rig.connector.notes().note(&rig.system_cx(), id).await {
        Ok(GranolaNoteRead::Found(n)) => *n,
        other => panic!("expected the note, got {other:?}"),
    }
}

async fn read(rig: &Rig, id: &str) -> Result<GranolaNoteRead, IntegrationsError> {
    rig.connector.notes().note(&rig.system_cx(), id).await
}

#[tokio::test]
async fn a_full_note_comes_with_its_inline_transcript() {
    let rig = Rig::new().await;
    let note = found(&rig, ids::NORTHWIND_1).await;
    assert_eq!(note.id, ids::NORTHWIND_1);
    assert_eq!(note.title.as_deref(), Some("Northwind kickoff"));
    assert_eq!(note.owner.email, "ada@wrapt.example");
    assert_eq!(note.attendees.len(), 3);
    assert_eq!(
        note.calendar_event.unwrap().calendar_event_id.as_deref(),
        Some("evt_northwind_kickoff")
    );
    assert!(note.folders.iter().any(|f| f.id == ids::WRAPT_FOLDER));
    assert_eq!(note.transcript.len(), 6);
    assert!(!note.summary_text.is_empty());
    let requests = rig.fake.requests();
    assert_eq!(requests.len(), 1, "one read");
    assert_eq!(requests[0].param("include"), Some("transcript"));
}

#[tokio::test]
async fn a_long_note_is_read_in_transcript_pages_with_its_metadata() {
    let rig = Rig::new().await;
    let wire = rig.fake.wire_note(ids::LONG_NOTE).unwrap();
    let note = found(&rig, ids::LONG_NOTE).await;

    let expected: Vec<&str> = wire["transcript"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap())
        .collect();
    assert_eq!(expected.len(), 450);
    let got: Vec<&str> = note.transcript.iter().map(|l| l.text.as_str()).collect();
    assert_eq!(got, expected, "every line, in order");

    assert_eq!(note.owner.email, wire["owner"]["email"].as_str().unwrap());
    assert_eq!(note.summary_text, wire["summary_text"].as_str().unwrap());
    assert_eq!(
        note.attendees.len(),
        wire["attendees"].as_array().unwrap().len()
    );
    assert_eq!(
        note.calendar_event.is_some(),
        !wire["calendar_event"].is_null()
    );
    assert!(note.folders.iter().any(|f| f.id == ids::WRAPT_FOLDER));
    assert_eq!(note.web_url, wire["web_url"].as_str().unwrap());

    let requests = rig.fake.requests();
    assert_eq!(requests[0].param("include"), Some("transcript"));
    assert_eq!(requests[1].path, format!("/v1/notes/{}", ids::LONG_NOTE));
    assert_eq!(requests[1].param("include"), None);
    let pages: Vec<_> = requests[2..].iter().collect();
    assert_eq!(pages.len(), 5, "450 lines in pages of 100");
    assert!(pages.iter().all(|r| r.param("page_size") == Some("100")));
}

#[tokio::test]
async fn a_rate_limit_after_two_transcript_pages_waits_and_keeps_the_pages_read() {
    let rig = Rig::new().await;
    // Requests so far: the 413, the metadata, page 1, page 2. The next one (page 3) is limited twice.
    let fake = rig.fake.clone();
    rig.gate.on_admit(move |n| {
        if n == 5 {
            fake.rate_limit_next(2, Some(1));
        }
    });
    let note = found(&rig, ids::LONG_NOTE).await;
    assert_eq!(note.transcript.len(), 450);

    let mut by_cursor: BTreeMap<Option<String>, usize> = BTreeMap::new();
    let mut order: Vec<Option<String>> = Vec::new();
    for r in rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/transcript"))
    {
        let cursor = r.param("cursor").map(str::to_owned);
        if !order.contains(&cursor) {
            order.push(cursor.clone());
        }
        *by_cursor.entry(cursor).or_default() += 1;
    }
    assert_eq!(order.len(), 5);
    assert_eq!(by_cursor[&order[0]], 1, "page 1 fetched once");
    assert_eq!(by_cursor[&order[1]], 1, "page 2 fetched once");
    assert_eq!(by_cursor[&order[2]], 3, "page 3: two limits, then success");
    assert_eq!(by_cursor[&order[3]], 1);
}

#[tokio::test]
async fn six_waits_are_allowed_and_a_seventh_limit_is_unavailable() {
    let rig = Rig::new().await;
    rig.fake.rate_limit_next(6, Some(0));
    assert_eq!(found(&rig, ids::NORTHWIND_1).await.transcript.len(), 6);
    assert_eq!(rig.fake.requests().len(), 7);

    let rig = Rig::new().await;
    rig.fake.rate_limit_next(100, Some(0));
    let e = read(&rig, ids::NORTHWIND_1).await.unwrap_err();
    assert_eq!(e, IntegrationsError::ProviderUnavailable);
    assert_eq!(
        rig.fake.requests().len(),
        7,
        "the first try and six retries"
    );
}

#[tokio::test]
async fn a_limit_without_retry_after_waits_the_default_then_succeeds() {
    let rig = Rig::new().await;
    rig.fake.rate_limit_next(1, None);
    assert_eq!(found(&rig, ids::NORTHWIND_1).await.id, ids::NORTHWIND_1);
}

#[tokio::test]
async fn the_total_wait_is_bounded() {
    let rig = Rig::with_limits(ReadLimits {
        max_wait: std::time::Duration::from_secs(5),
        max_total: std::time::Duration::from_millis(500),
        ..ReadLimits::default()
    })
    .await;
    rig.fake.rate_limit_next(1, Some(1));
    let e = read(&rig, ids::NORTHWIND_1).await.unwrap_err();
    assert_eq!(e, IntegrationsError::ProviderUnavailable);
    assert_eq!(rig.fake.requests().len(), 1, "no wait fits, so no retry");
}

#[tokio::test]
async fn the_default_limits_are_six_waits_of_ten_seconds_in_120_seconds_and_500_pages() {
    let d = ReadLimits::default();
    assert_eq!(d.max_wait, std::time::Duration::from_secs(10));
    assert_eq!(d.max_waits, 6);
    assert_eq!(d.max_total, std::time::Duration::from_secs(120));
    assert_eq!(d.max_transcript_pages, 500);
}

#[tokio::test]
async fn a_transcript_beyond_the_page_limit_is_rejected() {
    let rig = Rig::with_limits(ReadLimits {
        max_transcript_pages: 4,
        ..support::quick_limits()
    })
    .await;
    let e = read(&rig, ids::LONG_NOTE).await.unwrap_err();
    assert_eq!(
        e,
        IntegrationsError::ProviderRejected("transcript_too_long".to_owned())
    );
    let rig = Rig::with_limits(ReadLimits {
        max_transcript_pages: 5,
        ..support::quick_limits()
    })
    .await;
    assert_eq!(found(&rig, ids::LONG_NOTE).await.transcript.len(), 450);
}

#[tokio::test]
async fn notes_outside_the_folder_are_not_found() {
    let rig = Rig::new().await;
    for id in [
        ids::RESTRICTED_NOTE,
        ids::MARKETING_NOTE,
        ids::NO_FOLDER_NOTE,
    ] {
        assert_eq!(
            read(&rig, id).await.unwrap(),
            GranolaNoteRead::NotFound,
            "{id}"
        );
    }
}

#[tokio::test]
async fn a_note_in_a_subfolder_is_found_through_its_ancestors() {
    let rig = Rig::new().await;
    // The subfolder is the connection's folder; the root-only notes are outside it.
    rig.install(serde_json::json!({"folder_id": ids::SUBFOLDER}));
    assert_eq!(found(&rig, ids::NORTHWIND_1).await.id, ids::NORTHWIND_1);
    assert_eq!(
        read(&rig, ids::WEEKLY_1).await.unwrap(),
        GranolaNoteRead::NotFound
    );
}

#[tokio::test]
async fn the_ios_note_keeps_its_speakers_apart() {
    let rig = Rig::new().await;
    let note = found(&rig, ids::IOS_NOTE).await;
    let labels: std::collections::BTreeSet<_> = note
        .transcript
        .iter()
        .map(|l| l.speaker.diarization_label.clone().unwrap())
        .collect();
    assert_eq!(
        labels,
        ["Speaker A".to_owned(), "Speaker B".to_owned()].into()
    );
    assert!(
        note.transcript
            .iter()
            .all(|l| l.speaker.source == SpeakerSource::Microphone)
    );
}

#[tokio::test]
async fn unknown_unsummarised_and_malformed_ids_are_not_found() {
    let rig = Rig::new().await;
    for id in ["not_doesnotexist01", ids::UNSUMMARISED_NOTE] {
        assert_eq!(
            read(&rig, id).await.unwrap(),
            GranolaNoteRead::NotFound,
            "{id}"
        );
    }
    rig.fake.clear_requests();
    for id in ["", ".", "..", "a/b"] {
        assert_eq!(
            read(&rig, id).await.unwrap(),
            GranolaNoteRead::NotFound,
            "{id:?}"
        );
    }
    assert!(
        rig.fake.requests().is_empty(),
        "no call for an id that cannot be one"
    );
}

#[tokio::test]
async fn without_an_active_connection_it_is_not_configured() {
    let rig = Rig::new().await;
    *rig.host.conn.lock().unwrap() = None;
    assert_eq!(
        read(&rig, ids::NORTHWIND_1).await.unwrap(),
        GranolaNoteRead::NotConfigured
    );
    // A connector the core never handed its host to.
    let lone = GranolaConnector::new(rig.fake.base_url()).unwrap();
    assert_eq!(
        lone.notes()
            .note(&rig.system_cx(), ids::NORTHWIND_1)
            .await
            .unwrap(),
        GranolaNoteRead::NotConfigured
    );
    assert!(rig.fake.requests().is_empty());
}

#[tokio::test]
async fn only_system_and_service_account_contexts_may_read() {
    let rig = Rig::new().await;
    for kind in [
        PrincipalKind::Session,
        PrincipalKind::Pat,
        PrincipalKind::Agent,
        PrincipalKind::Ticket,
    ] {
        let e = rig
            .connector
            .notes()
            .note(&rig.cx_of(kind), ids::NORTHWIND_1)
            .await
            .unwrap_err();
        assert_eq!(e, IntegrationsError::Forbidden, "{kind:?}");
    }
    assert!(rig.fake.requests().is_empty());
    let ok = rig
        .connector
        .notes()
        .note(&rig.cx_of(PrincipalKind::ServiceAccount), ids::NORTHWIND_1)
        .await
        .unwrap();
    assert!(matches!(ok, GranolaNoteRead::Found(_)));
}

#[tokio::test]
async fn provider_failures_map_to_integration_errors() {
    let rig = Rig::new().await;
    rig.fake.fail_next(1, 503);
    assert_eq!(
        read(&rig, ids::NORTHWIND_1).await.unwrap_err(),
        IntegrationsError::ProviderUnavailable
    );
    rig.fake.revoke_key();
    assert!(matches!(
        read(&rig, ids::NORTHWIND_1).await.unwrap_err(),
        IntegrationsError::ProviderRejected(_)
    ));
    let rig = Rig::new().await;
    rig.fake.fail_next(1, 400);
    assert!(matches!(
        read(&rig, ids::NORTHWIND_1).await.unwrap_err(),
        IntegrationsError::ProviderRejected(_)
    ));
}

#[tokio::test]
async fn a_malformed_body_is_a_bad_response() {
    use axum::Router;
    use axum::routing::get;
    let app = Router::new().fallback(get(|| async { "{\"id\": 5}" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = url::Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let rig = Rig::new().await;
    let connector = GranolaConnector::new(base).unwrap();
    connector.bind_host(rig.host.clone());
    let e = connector
        .notes()
        .note(&rig.system_cx(), ids::NORTHWIND_1)
        .await
        .unwrap_err();
    assert_eq!(
        e,
        IntegrationsError::ProviderRejected("bad_response".to_owned())
    );
}

#[tokio::test]
async fn private_notes_and_attachments_never_reach_the_note() {
    let rig = Rig::new().await;
    let wire = rig
        .fake
        .wire_note(ids::PRIVATE_FIELDS_NOTE)
        .unwrap()
        .to_string();
    assert!(wire.contains("PRIVATE-NOTE-TEXT") && wire.contains("ATTACHMENT-URL-SECRET"));
    let note = found(&rig, ids::PRIVATE_FIELDS_NOTE).await;
    let json = serde_json::to_string(&note).unwrap();
    for secret in [
        "PRIVATE-NOTE",
        "salary",
        "ATTACHMENT-URL-SECRET",
        "att_photo",
        "private_notes",
        "attachments",
    ] {
        assert!(!json.contains(secret), "{secret} leaked");
    }
    assert!(!format!("{note:?}").contains("PRIVATE"));
}

#[tokio::test]
async fn the_fake_notes_serve_the_fixtures() {
    let rig = Rig::new().await;
    let fake = FakeGranolaNotes::new(Fixtures::load_default(), ids::WRAPT_FOLDER);
    let cx = rig.system_cx();
    let GranolaNoteRead::Found(n) = fake.note(&cx, ids::NORTHWIND_1).await.unwrap() else {
        panic!("found");
    };
    assert_eq!(n.transcript.len(), 6);
    assert_eq!(
        fake.note(&cx, ids::RESTRICTED_NOTE).await.unwrap(),
        GranolaNoteRead::NotFound
    );
    assert_eq!(
        FakeGranolaNotes::unconfigured()
            .note(&cx, ids::NORTHWIND_1)
            .await
            .unwrap(),
        GranolaNoteRead::NotConfigured
    );
}

#[tokio::test]
async fn deleted_note_reads_as_not_found() {
    let rig = Rig::new().await;
    rig.fake.delete(ids::NORTHWIND_1, rig.now());
    assert_eq!(
        read(&rig, ids::NORTHWIND_1).await.unwrap(),
        GranolaNoteRead::NotFound
    );
}

#[tokio::test]
async fn deleted_long_note_reads_as_not_found_without_transcript_pages() {
    let rig = Rig::new().await;
    rig.fake.delete(ids::LONG_NOTE, rig.now());
    assert_eq!(
        read(&rig, ids::LONG_NOTE).await.unwrap(),
        GranolaNoteRead::NotFound
    );
    assert!(
        rig.fake
            .requests()
            .iter()
            .all(|r| !r.path.ends_with("/transcript")),
        "no transcript page is fetched for a deleted note"
    );
}

#[tokio::test]
async fn read_deadline_applies_to_successful_pages() {
    let rig = Rig::with_limits(ReadLimits {
        max_total: std::time::Duration::from_millis(300),
        ..support::quick_limits()
    })
    .await;
    rig.fake
        .delay_responses(std::time::Duration::from_millis(150));
    let e = read(&rig, ids::LONG_NOTE).await.unwrap_err();
    assert_eq!(e, IntegrationsError::ProviderUnavailable);
    let pages = rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.ends_with("/transcript"))
        .count();
    assert!(pages < 5, "the read stopped early, got {pages} pages");
}
