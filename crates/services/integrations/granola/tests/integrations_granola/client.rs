//! The Granola client against the fake (D8): typed parsing, the private fields the model drops,
//! the gate, rate limits, the one retry after a rejected key, and the error mapping.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::granola::{GranolaNote, SpeakerAttribution, SpeakerSource};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError, TokenSource};
use wrapt_integrations_granola::client::{
    self, Client, GATE_KEY, ListNotes, PER_MINUTE, TRANSCRIPT_TOO_LARGE, Via,
};
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};

#[derive(Default)]
struct Gate {
    admitted: Mutex<Vec<(String, u32)>>,
    outcomes: Mutex<Vec<CallOutcome>>,
}

#[async_trait]
impl CallGate for Gate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        self.admitted
            .lock()
            .unwrap()
            .push((key.to_owned(), per_minute));
        Ok(())
    }

    async fn record(&self, outcome: CallOutcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }
}

/// Hands out `tokens` in order: the next one after each `rejected`.
struct Tokens {
    tokens: Vec<String>,
    rejected: Mutex<Vec<String>>,
}

impl Tokens {
    fn new(tokens: &[&str]) -> Self {
        Self {
            tokens: tokens.iter().map(|t| (*t).to_owned()).collect(),
            rejected: Mutex::default(),
        }
    }

    fn rejected(&self) -> Vec<String> {
        self.rejected.lock().unwrap().clone()
    }
}

#[async_trait]
impl TokenSource for Tokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        let n = self
            .rejected
            .lock()
            .unwrap()
            .len()
            .min(self.tokens.len() - 1);
        Ok(SecretString::from(self.tokens[n].clone()))
    }

    async fn rejected(&self, used: &SecretString) {
        self.rejected
            .lock()
            .unwrap()
            .push(used.expose_secret().to_owned());
    }
}

struct Rig {
    fake: FakeGranola,
    gate: Gate,
    tokens: Tokens,
    client: Client,
    now: Timestamp,
}

impl Rig {
    async fn new() -> Self {
        let fake = FakeGranola::start(Fixtures::load_default()).await;
        let key = fake.api_key();
        Self::with_tokens(fake, Tokens::new(&[&key]))
    }

    fn with_tokens(fake: FakeGranola, tokens: Tokens) -> Self {
        let now = fake.now();
        Self {
            fake,
            gate: Gate::default(),
            tokens,
            client: Client::new().expect("tls"),
            now,
        }
    }

    fn base(&self) -> url::Url {
        self.fake.base_url()
    }

    fn outcomes(&self) -> Vec<CallOutcome> {
        self.gate.outcomes.lock().unwrap().clone()
    }
}

macro_rules! via {
    ($rig:expr, $base:ident) => {{
        $base = $rig.base();
        Via {
            base: &$base,
            gate: &$rig.gate,
            tokens: &$rig.tokens,
            now: $rig.now,
        }
    }};
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

#[tokio::test]
async fn list_notes_parses_the_page_and_sends_the_filters() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    let page = rig
        .client
        .list_notes(
            &via,
            &ListNotes {
                folder_id: Some(ids::WRAPT_FOLDER.to_owned()),
                created_after: Some(ts("2026-10-20T00:00:00Z")),
                page_size: Some(2),
                ..ListNotes::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.notes.len(), 2);
    assert!(page.has_more);
    let cursor = page.cursor.clone().expect("cursor");
    assert_eq!(page.notes[0].id, ids::NORTHWIND_2);
    assert_eq!(page.notes[0].owner.email, "ada@wrapt.example");
    assert!(page.notes[0].deleted_at.is_none());

    let next = rig
        .client
        .list_notes(
            &via,
            &ListNotes {
                folder_id: Some(ids::WRAPT_FOLDER.to_owned()),
                created_after: Some(ts("2026-10-20T00:00:00Z")),
                page_size: Some(2),
                cursor: Some(cursor),
                ..ListNotes::default()
            },
        )
        .await
        .unwrap();
    assert!(!next.has_more && next.cursor.is_none());
    assert_eq!(next.notes.len(), 1, "northwind2 and adhoc, then ios");

    let log = rig.fake.requests();
    assert_eq!(log[0].param("folder_id"), Some(ids::WRAPT_FOLDER));
    assert_eq!(log[0].param("created_after"), Some("2026-10-20T00:00:00Z"));
    assert_eq!(log[0].param("page_size"), Some("2"));
    assert_eq!(log[0].param("cursor"), None);
}

#[tokio::test]
async fn get_note_parses_the_full_note_and_maps_it() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    let note = rig
        .client
        .get_note(&via, ids::NORTHWIND_1, true)
        .await
        .unwrap();
    assert_eq!(note.id, ids::NORTHWIND_1);
    assert!(note.web_url.starts_with("https://"));
    assert_eq!(note.calendar_event.as_ref().unwrap().invitees.len(), 2);
    assert_eq!(note.folder_membership.len(), 2);
    assert_eq!(note.space_membership.len(), 1);
    assert_eq!(note.transcript.as_ref().unwrap().len(), 6);
    let log = rig.fake.requests();
    assert_eq!(log[0].param("include"), Some("transcript"));

    let domain = note.into_domain().unwrap();
    assert_eq!(domain.folders.len(), 2);
    let sub = domain
        .folders
        .iter()
        .find(|f| f.id == ids::SUBFOLDER)
        .unwrap();
    assert_eq!(sub.parent_id.as_deref(), Some(ids::WRAPT_FOLDER));
    let event = domain.calendar_event.unwrap();
    assert_eq!(event.scheduled_start, Some(ts("2026-10-13T14:00:00Z")));
    assert_eq!(event.scheduled_end, Some(ts("2026-10-13T14:45:00Z")));
    assert_eq!(event.organiser.as_deref(), Some("ada@wrapt.example"));
    assert_eq!(
        event.invitees,
        vec!["nora@northwind.example", "nils@northwind.example"]
    );
    assert_eq!(domain.attendees.len(), 3);
    assert_eq!(domain.transcript.len(), 6);
    assert!(
        domain
            .transcript
            .windows(2)
            .all(|w| w[0].start_time <= w[1].start_time)
    );
    assert_eq!(
        domain.transcript[0].speaker.attribution,
        Some(SpeakerAttribution::Me)
    );
    assert_eq!(domain.transcript[1].speaker.source, SpeakerSource::Speaker);

    // Without include there is no transcript.
    let meta = rig
        .client
        .get_note(&via, ids::NORTHWIND_1, false)
        .await
        .unwrap();
    assert!(meta.transcript.is_none());
    assert!(meta.into_domain().unwrap().transcript.is_empty());
}

#[tokio::test]
async fn private_notes_and_attachments_never_reach_the_domain_note() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    // The wire does carry them (see tests/fake.rs); the model has no field for them.
    let note = rig
        .client
        .get_note(&via, ids::PRIVATE_FIELDS_NOTE, true)
        .await
        .unwrap();
    let wire_debug = format!("{note:?}");
    let domain: GranolaNote = note.into_domain().unwrap();
    for shown in [
        serde_json::to_string(&domain).unwrap(),
        format!("{domain:?}"),
        wire_debug,
    ] {
        for secret in [
            "PRIVATE-NOTE",
            "ATTACHMENT-URL-SECRET",
            "att_photo",
            "attachments",
            "private_notes",
        ] {
            assert!(!shown.contains(secret), "{secret} leaked into {shown}");
        }
    }
}

#[tokio::test]
async fn transcript_pages_and_folders_parse() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    let first = rig
        .client
        .get_transcript_page(&via, ids::LONG_NOTE, None, Some(100))
        .await
        .unwrap();
    assert_eq!(first.transcript.len(), 100);
    assert!(first.has_more);
    let second = rig
        .client
        .get_transcript_page(&via, ids::LONG_NOTE, first.cursor.as_deref(), Some(100))
        .await
        .unwrap();
    assert!(second.transcript[0].start_time > first.transcript[99].start_time);

    let folders = rig.client.list_folders(&via, None).await.unwrap();
    assert_eq!(folders.folders.len(), 4);
    assert!(!folders.has_more);
    let sub = folders
        .folders
        .iter()
        .find(|f| f.id == ids::SUBFOLDER)
        .unwrap();
    assert_eq!(sub.parent_folder_id.as_deref(), Some(ids::WRAPT_FOLDER));
    assert_eq!(sub.space_id.as_deref(), Some(ids::MAIN_SPACE));
}

#[tokio::test]
async fn every_call_is_admitted_with_the_workspace_key_and_240_a_minute() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    rig.client.list_folders(&via, None).await.unwrap();
    rig.client
        .get_note(&via, ids::WEEKLY_1, false)
        .await
        .unwrap();
    let admitted = rig.gate.admitted.lock().unwrap().clone();
    assert_eq!(GATE_KEY, "granola:workspace");
    assert_eq!(PER_MINUTE, 240);
    assert_eq!(admitted, vec![("granola:workspace".to_owned(), 240); 2]);
    assert_eq!(rig.outcomes(), vec![CallOutcome::Ok, CallOutcome::Ok]);
}

#[tokio::test]
async fn a_429_with_retry_after_is_rate_limited_with_that_delay() {
    let rig = Rig::new().await;
    rig.fake.rate_limit_next(1, Some(7));
    let base;
    let via = via!(rig, base);
    let err = rig.client.list_folders(&via, None).await.unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    assert_eq!(
        rig.outcomes(),
        vec![CallOutcome::RateLimited {
            retry_after: Duration::from_secs(7)
        }]
    );
    assert!(rig.tokens.rejected().is_empty());
}

#[tokio::test]
async fn a_429_without_retry_after_waits_five_seconds() {
    let rig = Rig::new().await;
    rig.fake.rate_limit_next(1, None);
    let base;
    let via = via!(rig, base);
    let err = rig
        .client
        .list_notes(&via, &ListNotes::default())
        .await
        .unwrap_err();
    assert_eq!(
        err,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(5)
        }
    );
    assert_eq!(
        rig.outcomes(),
        vec![CallOutcome::RateLimited {
            retry_after: Duration::from_secs(5)
        }]
    );
}

#[tokio::test]
async fn a_5xx_is_transient_and_counts_as_a_failure() {
    let rig = Rig::new().await;
    rig.fake.fail_next(1, 503);
    let base;
    let via = via!(rig, base);
    let err = rig.client.list_folders(&via, None).await.unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");
    assert_eq!(rig.outcomes(), vec![CallOutcome::Failure]);
}

#[tokio::test]
async fn a_dead_connection_is_transient() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    rig.fake.stop_serving().await;
    let err = rig.client.list_folders(&via, None).await.unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");
    assert_eq!(rig.outcomes(), vec![CallOutcome::Failure]);
}

#[tokio::test]
async fn a_401_is_retried_once_with_a_fresh_token() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let key = fake.api_key();
    let rig = Rig::with_tokens(fake, Tokens::new(&["grn_stale_example", &key]));
    let base;
    let via = via!(rig, base);
    let folders = rig.client.list_folders(&via, None).await.unwrap();
    assert_eq!(folders.folders.len(), 4);
    assert_eq!(rig.tokens.rejected(), vec!["grn_stale_example".to_owned()]);
    assert_eq!(rig.fake.requests().len(), 2);
    assert_eq!(
        rig.gate.admitted.lock().unwrap().len(),
        2,
        "each attempt is admitted"
    );
}

#[tokio::test]
async fn a_403_counts_like_a_401() {
    let rig = Rig::new().await;
    rig.fake.fail_next(1, 403);
    let base;
    let via = via!(rig, base);
    rig.client.list_folders(&via, None).await.unwrap();
    assert_eq!(rig.tokens.rejected().len(), 1);
}

#[tokio::test]
async fn two_401s_are_an_invalid_grant_that_does_not_show_the_key() {
    let fake = FakeGranola::start(Fixtures::load_default()).await;
    let rig = Rig::with_tokens(fake, Tokens::new(&["grn_secret_wrong_example"]));
    let base;
    let via = via!(rig, base);
    let err = rig.client.list_folders(&via, None).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert_eq!(rig.fake.requests().len(), 2, "one retry, no more");
    assert_eq!(rig.tokens.rejected().len(), 2);
    for shown in [
        format!("{err:?}"),
        err.to_string(),
        format!("{via:?}"),
        format!("{:?}", rig.client),
    ] {
        assert!(!shown.contains("grn_secret_wrong_example"), "{shown}");
    }
}

#[tokio::test]
async fn http_statuses_map_to_connector_errors() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    let err = rig
        .client
        .get_note(&via, "not_unknown0000000", false)
        .await
        .unwrap_err();
    assert_eq!(err, ConnectorError::NotFound);
    let err = rig
        .client
        .get_note(&via, ids::UNSUMMARISED_NOTE, false)
        .await
        .unwrap_err();
    assert_eq!(err, ConnectorError::NotFound);
    let err = rig
        .client
        .list_notes(
            &via,
            &ListNotes {
                page_size: Some(99),
                ..ListNotes::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "http_400"),
        "{err:?}"
    );
    // The provider answered: not a failure for the breaker.
    assert_eq!(rig.outcomes(), vec![CallOutcome::Ok; 3]);
}

#[tokio::test]
async fn a_413_is_the_transcript_too_large_error() {
    let rig = Rig::new().await;
    let base;
    let via = via!(rig, base);
    let err = rig
        .client
        .get_note(&via, ids::LONG_NOTE, true)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == TRANSCRIPT_TOO_LARGE),
        "{err:?}"
    );
    assert!(client::is_transcript_too_large(&err));
    assert!(!client::is_transcript_too_large(&ConnectorError::NotFound));
    // The note without the transcript still reads.
    let meta = rig
        .client
        .get_note(&via, ids::LONG_NOTE, false)
        .await
        .unwrap();
    assert_eq!(meta.id, ids::LONG_NOTE);
}

#[tokio::test]
async fn a_malformed_body_is_a_bad_response_not_a_panic() {
    let rig = Rig::new().await;
    // A note without its required `web_url`, and one with a timestamp that is not one.
    let mut no_url = rig.fake.wire_note(ids::ADHOC_NOTE).unwrap();
    no_url["id"] = "not_nourl0000000a".into();
    no_url.as_object_mut().unwrap().remove("web_url");
    rig.fake.add_note(no_url);
    let mut bad_time = rig.fake.wire_note(ids::ADHOC_NOTE).unwrap();
    bad_time["id"] = "not_badtime000000a".into();
    bad_time["updated_at"] = "last tuesday".into();
    rig.fake.add_note(bad_time);
    let base;
    let via = via!(rig, base);
    for id in ["not_nourl0000000a", "not_badtime000000a"] {
        let err = rig.client.get_note(&via, id, false).await.unwrap_err();
        assert!(
            matches!(&err, ConnectorError::Permanent { code, .. } if code == "bad_response"),
            "{err:?}"
        );
    }
}
