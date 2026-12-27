//! Contract tests against the real Granola API (D12). They run only when
//! `WRAPT_GRANOLA_CONTRACT_API_KEY` is set (a workspace key); read-only; they print counts,
//! never content. Without the key every test passes at once, so CI is unaffected.
//! `WRAPT_GRANOLA_CONTRACT_FOLDER_ID` (a `fol_...` id) limits the listings to one folder.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

use crate::support;

use std::sync::Arc;

use serde_json::json;
use support::{Gate, Key, TestHost};
use wrapt_core::time::{Clock, ManualClock, SystemClock, Timestamp};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{Budget, ConnCtx, ConnectionInfo, Connector as _, SyncMode};
use wrapt_integrations_granola::GranolaConnector;
use wrapt_integrations_granola::client::{Client, ListNotes, Via, is_transcript_too_large};

const BASE: &str = "https://public-api.granola.ai";

struct Live {
    key: String,
    folder: Option<String>,
}

fn live() -> Option<Live> {
    let Ok(key) = std::env::var("WRAPT_GRANOLA_CONTRACT_API_KEY") else {
        println!("skipped: WRAPT_GRANOLA_CONTRACT_API_KEY is not set");
        return None;
    };
    let folder = std::env::var("WRAPT_GRANOLA_CONTRACT_FOLDER_ID")
        .ok()
        .filter(|f| !f.is_empty());
    Some(Live { key, folder })
}

fn now() -> Timestamp {
    SystemClock.now()
}

fn ctx(live: &Live) -> ConnCtx {
    let config = match &live.folder {
        Some(f) => json!({"folder_id": f}),
        None => json!({}),
    };
    ConnCtx {
        connection: ConnectionInfo {
            id: ConnectionId::new(),
            provider: "granola".to_owned(),
            scope_kind: ScopeKind::Org,
            external_account_id: "workspace".to_owned(),
            owner_user_id: None,
            status: Status::Active,
            config,
            metadata: json!({}),
            granted_scopes: vec![],
        },
        tokens: Arc::new(Key(live.key.clone())),
        gate: Arc::new(Gate::default()),
        now: now(),
    }
}

#[tokio::test]
async fn list_notes_parses_with_page_size_one() {
    let Some(live) = live() else { return };
    let base = url::Url::parse(BASE).unwrap();
    let conn = ctx(&live);
    let client = Client::new().unwrap();
    let page = client
        .list_notes(
            &Via::of(&base, &conn),
            &ListNotes {
                folder_id: live.folder.clone(),
                page_size: Some(1),
                ..ListNotes::default()
            },
        )
        .await
        .unwrap();
    assert!(page.notes.len() <= 1);
    println!(
        "list notes: {} note(s), has_more {}",
        page.notes.len(),
        page.has_more
    );
}

#[tokio::test]
async fn get_note_with_transcript_or_the_413_path() {
    let Some(live) = live() else { return };
    let base = url::Url::parse(BASE).unwrap();
    let conn = ctx(&live);
    let client = Client::new().unwrap();
    let via = Via::of(&base, &conn);
    let page = client
        .list_notes(
            &via,
            &ListNotes {
                folder_id: live.folder.clone(),
                page_size: Some(1),
                ..ListNotes::default()
            },
        )
        .await
        .unwrap();
    let Some(first) = page.notes.first() else {
        println!("no notes to read");
        return;
    };
    match client.get_note(&via, &first.id, true).await {
        Ok(note) => println!(
            "get note: {} transcript line(s)",
            note.transcript.as_ref().map_or(0, Vec::len)
        ),
        Err(e) if is_transcript_too_large(&e) => {
            let meta = client.get_note(&via, &first.id, false).await.unwrap();
            let lines = client
                .get_transcript_page(&via, &first.id, None, Some(100))
                .await
                .unwrap();
            println!(
                "get note: 413 path, {} line(s) on the first page (note has {} folder(s))",
                lines.transcript.len(),
                meta.folder_membership.len()
            );
        }
        Err(e) => panic!("get note failed: {e}"),
    }
}

#[tokio::test]
async fn list_folders_parses() {
    let Some(live) = live() else { return };
    let base = url::Url::parse(BASE).unwrap();
    let conn = ctx(&live);
    let page = Client::new()
        .unwrap()
        .list_folders(&Via::of(&base, &conn), None)
        .await
        .unwrap();
    println!("list folders: {} folder(s)", page.folders.len());
}

#[tokio::test]
async fn poll_and_reconcile_return_pages() {
    let Some(live) = live() else { return };
    let Some(folder) = live.folder.clone() else {
        println!("skipped: WRAPT_GRANOLA_CONTRACT_FOLDER_ID is not set (sync needs a folder)");
        return;
    };
    let connector = GranolaConnector::new(url::Url::parse(BASE).unwrap()).unwrap();
    let conn = ctx(&live);
    let source = connector.sync().unwrap();
    let budget = |since| Budget {
        deadline: Timestamp::from_jiff(now().as_jiff() + jiff::SignedDuration::from_secs(120)),
        max_pages: 1,
        since,
    };
    let day_ago = Timestamp::from_jiff(now().as_jiff() - jiff::SignedDuration::from_hours(24));
    let poll = source
        .sync(
            &conn_with(&conn, &folder),
            "granola_note_changes",
            SyncMode::Incremental,
            None,
            budget(Some(day_ago)),
        )
        .await
        .unwrap();
    let reconcile = source
        .sync(
            &conn_with(&conn, &folder),
            "granola_note",
            SyncMode::Reconcile,
            None,
            budget(Some(day_ago)),
        )
        .await
        .unwrap();
    println!(
        "poll: {} item(s), done {}; reconcile: {} item(s), done {}",
        poll.items.len(),
        poll.done,
        reconcile.items.len(),
        reconcile.done
    );
}

fn conn_with(conn: &ConnCtx, folder: &str) -> ConnCtx {
    let mut c = conn.clone();
    c.connection.config = json!({"folder_id": folder});
    c
}

#[tokio::test]
async fn the_domain_read_goes_through_the_connector() {
    let Some(live) = live() else { return };
    let Some(folder) = live.folder.clone() else {
        println!("skipped: WRAPT_GRANOLA_CONTRACT_FOLDER_ID is not set");
        return;
    };
    let connector = GranolaConnector::new(url::Url::parse(BASE).unwrap()).unwrap();
    let conn = conn_with(&ctx(&live), &folder);
    let host = Arc::new(TestHost {
        conn: std::sync::Mutex::new(Some(conn.clone())),
    });
    connector.bind_host(host);
    let source = connector.sync().unwrap();
    let page = source
        .sync(
            &conn,
            "granola_note",
            SyncMode::Backfill,
            None,
            Budget {
                deadline: Timestamp::from_jiff(
                    now().as_jiff() + jiff::SignedDuration::from_secs(120),
                ),
                max_pages: 1,
                since: None,
            },
        )
        .await
        .unwrap();
    let Some(item) = page.items.first() else {
        println!("no notes in the folder");
        return;
    };
    let id = item.payload_json().unwrap()["note_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let cx = wrapt_core::Ctx::system("contract", Arc::new(ManualClock::new(now())));
    let read = connector.notes().note(&cx, &id).await.unwrap();
    println!(
        "domain read: {}",
        match read {
            wrapt_integrations_api::granola::GranolaNoteRead::Found(n) =>
                format!("found, {} transcript line(s)", n.transcript.len()),
            other => format!("{other:?}"),
        }
    );
}
