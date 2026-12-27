//! The demo dataset (OS6f, ADR-0120 section 7): a small fictional page tree in a workspace space
//! of the first project, tagged in `notes.demo_record`, removable again.
//!
//! `apply_demo` holds a transaction-scoped advisory lock for the whole run (a second apply waits,
//! finds the tags and skips), creates each missing page through the service and tags it straight
//! after with the page's version and its collaborative-document sequence. A crash between the two
//! leaves an untagged ordinary page, which is never removed. No idempotency keys: the tags are the
//! guard. The space itself is not tagged (a space cannot be archived while trashed pages remain,
//! so it stays after a removal and the next apply reuses it).
//!
//! `remove_demo` takes each tag in reverse creation order in one transaction that holds the
//! space's tree lock, the write barrier of every document in the page's live subtree and the rows
//! `FOR UPDATE`, then checks that the page and every live page below it is a tagged demo page
//! whose version and document sequence still equal their tags. Only then does it trash the
//! subtree through the module's own trash code in that transaction. Anything else is kept (its
//! tag dropped, so it becomes an ordinary page).
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_notes_api::{CreateNote, CreateSpace, NotesError, PREFIX, SpaceKind};

use crate::NotesDeps;
use crate::SCHEMA;
use crate::page_sql::{self, Which};
use crate::service::{Failure, Service, unavailable};
use crate::tree::MAX_SUBTREE;

/// The advisory lock that serializes the module's demo applies.
const APPLY_LOCK: &str = "notes.demo.apply";
/// The tag kind of a page.
const KIND: &str = "page";
/// The demo space's name.
const SPACE: &str = "Example workspace";

/// What `remove_demo` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DemoRemoval {
    /// Pages trashed.
    pub removed: u32,
    /// Tagged pages kept (edited, trashed, gone, or with a live page below that is not an
    /// unedited demo page).
    pub kept: u32,
}

struct Page {
    slug: &'static str,
    parent: Option<&'static str>,
    title: &'static str,
    icon: Option<&'static str>,
    markdown: &'static str,
}

const PAGES: [Page; 4] = [
    Page {
        slug: "welcome",
        parent: None,
        title: "Welcome",
        icon: Some("👋"),
        markdown: "# Welcome\n\nThis space holds a few example pages. Edit them, move them or remove them: they are only here to show how pages look.\n\n## What you can do here\n\n- Write down how your team works\n- Link pages to tasks and people\n- Keep decisions where everyone can find them\n",
    },
    Page {
        slug: "getting-started",
        parent: Some("welcome"),
        title: "Getting started",
        icon: None,
        markdown: "## First steps\n\n1. Create a page from the plus button\n2. Give it a clear title\n3. Share it with the people who need it\n\n> [!NOTE]\n> Pages save as you type.\n",
    },
    Page {
        slug: "working-agreements",
        parent: Some("welcome"),
        title: "Working agreements",
        icon: Some("🤝"),
        markdown: "## How we work\n\n- Keep meetings short and write down what was decided\n- Review each other's work within a day\n- Ask for help early\n",
    },
    Page {
        slug: "glossary",
        parent: Some("getting-started"),
        title: "Glossary",
        icon: None,
        markdown: "## Terms\n\n| Term | Meaning |\n| --- | --- |\n| Page | A document in a space |\n| Space | A group of pages with shared access |\n",
    },
];

fn failed(f: Failure) -> NotesError {
    NotesError::from(f)
}

fn store(e: impl std::fmt::Display) -> NotesError {
    unavailable(e)
}

/// Fails with `Unavailable` while the purge fence is set (read `FOR SHARE`, so a purge that sets
/// it waits for this transaction).
async fn ensure_open(tx: &mut Tx) -> Result<(), Failure> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM notes.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    if set.unwrap_or(false) {
        return Err(NotesError::Unavailable.into());
    }
    Ok(())
}

async fn begin(deps: &NotesDeps, cx: &Ctx) -> Result<Tx, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    ensure_open(&mut tx).await?;
    Ok(tx)
}

/// The write barrier of the page's document (the collaboration writer holds it per flush).
async fn barrier(tx: &mut Tx, note: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('notes.doc:' || $1, 0))")
        .bind(note.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

const DOC_SEQ: &str = "GREATEST(\
    (SELECT max(seq) FROM notes.doc_update WHERE note_id = n.id), \
    (SELECT upto_seq FROM notes.doc_snapshot WHERE note_id = n.id), 0)";

/// Creates the demo pages that have no tag yet in the demo space of the first project, tagging each.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a service or store failure.
pub async fn apply_demo(deps: &NotesDeps, cx: &Ctx) -> Result<u32, NotesError> {
    let mut lock = begin(deps, cx).await.map_err(failed)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(APPLY_LOCK)
        .execute(&mut *lock)
        .await
        .map_err(store)?;
    let result = run_apply(deps, cx).await;
    lock.rollback().await.map_err(store)?;
    result
}

async fn run_apply(deps: &NotesDeps, cx: &Ctx) -> Result<u32, NotesError> {
    let service = crate::service(deps.clone());
    Service::new(deps.clone()).enabled(cx)?;
    let mut tx = begin(deps, cx).await.map_err(failed)?;
    let tagged: Vec<(String, String)> =
        sqlx::query_as("SELECT slug, entity_key FROM notes.demo_record")
            .fetch_all(&mut *tx)
            .await
            .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut keys: std::collections::HashMap<String, String> = tagged.into_iter().collect();
    if PAGES.iter().all(|p| keys.contains_key(p.slug)) {
        return Ok(0);
    }
    let spaces = service.list_spaces(cx).await?;
    let space = match spaces
        .into_iter()
        .find(|s| s.name == SPACE && s.kind == SpaceKind::Workspace && s.archived_at.is_none())
    {
        Some(found) => found,
        None => {
            service
                .create_space(
                    cx,
                    CreateSpace {
                        name: SPACE.to_owned(),
                        icon: Some("📖".to_owned()),
                        kind: SpaceKind::Workspace,
                        default_role: None,
                        default_agent_policy: None,
                        project: Some(wrapt_projects_api::DEFAULT_PROJECT_ID.to_string()),
                    },
                )
                .await?
        }
    };
    let mut created = 0_u32;
    for page in &PAGES {
        if keys.contains_key(page.slug) {
            continue;
        }
        let parent = match page.parent {
            Some(slug) => match keys.get(slug) {
                Some(key) => Some(key.clone()),
                None => continue,
            },
            None => None,
        };
        let note = service
            .create(
                cx,
                CreateNote {
                    space_id: space.id,
                    parent,
                    title: Some(page.title.to_owned()),
                    icon: page.icon.map(str::to_owned),
                    markdown: Some(page.markdown.to_owned()),
                    attach_to: Vec::new(),
                    after: None,
                    before: None,
                    project: None,
                    idempotency_key: None,
                },
            )
            .await?;
        tag(deps, cx, page.slug, &note.key, note.version.get()).await?;
        keys.insert(page.slug.to_owned(), note.key);
        created += 1;
    }
    Ok(created)
}

/// Tags the page `key` with the version the seeder's own create returned and the document
/// sequence as it is now, under the document's write barrier. A person's edit that already moved
/// the stored version is not adopted: the tag stays older, so removal counts the page as edited.
async fn tag(
    deps: &NotesDeps,
    cx: &Ctx,
    slug: &str,
    key: &str,
    version: i64,
) -> Result<(), NotesError> {
    let number: i64 = key
        .trim_start_matches(&format!("{PREFIX}-"))
        .parse()
        .map_err(store)?;
    let mut tx = begin(deps, cx).await.map_err(failed)?;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM notes.note WHERE number = $1")
        .bind(number)
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    barrier(&mut tx, id).await.map_err(store)?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO notes.demo_record (slug, entity_key, kind, version, doc_seq, created_at) \
         SELECT $1, $2, $3, $5::bigint, {DOC_SEQ}, clock_timestamp() FROM notes.note n WHERE n.id = $4"
    )))
    .bind(slug)
    .bind(key)
    .bind(KIND)
    .bind(id)
    .bind(version)
    .execute(&mut *tx)
    .await
    .map_err(store)?;
    tx.commit().await.map_err(store)?;
    Ok(())
}

enum Outcome {
    Removed(u32),
    Kept,
}

/// Removes the tagged pages that nobody edited, newest first; keeps and reports the rest.
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn remove_demo(deps: &NotesDeps, cx: &Ctx) -> Result<DemoRemoval, NotesError> {
    let service = Service::new(deps.clone());
    service.enabled(cx)?;
    let mut tx = begin(deps, cx).await.map_err(failed)?;
    let slugs: Vec<String> = sqlx::query_scalar(
        "SELECT slug FROM notes.demo_record ORDER BY created_at DESC, slug DESC",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    let mut out = DemoRemoval::default();
    for slug in slugs {
        let (svc, caller, tag_slug) = (service.clone(), cx.clone(), slug.clone());
        let outcome = retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), move |tx| {
            let (svc, caller, tag_slug) = (svc.clone(), caller.clone(), tag_slug.clone());
            Box::pin(async move { remove_one(&svc, tx, &caller, &tag_slug).await })
        })
        .await
        .map_err(failed)?;
        match outcome {
            Some(Outcome::Removed(n)) => out.removed += n,
            Some(Outcome::Kept) => out.kept += 1,
            None => {}
        }
    }
    Ok(out)
}

async fn drop_tags(tx: &mut Tx, keys: &[String]) -> Result<u64, sqlx::Error> {
    Ok(
        sqlx::query("DELETE FROM notes.demo_record WHERE entity_key = ANY($1)")
            .bind(keys.to_vec())
            .execute(&mut **tx)
            .await?
            .rows_affected(),
    )
}

async fn remove_one(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    slug: &str,
) -> Result<Option<Outcome>, Failure> {
    ensure_open(tx).await?;
    let tag: Option<String> =
        sqlx::query_scalar("SELECT entity_key FROM notes.demo_record WHERE slug = $1")
            .bind(slug)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(key) = tag else {
        return Ok(None);
    };
    let Some(Which::Number(number)) = page_sql::parse_key(&key) else {
        drop_tags(tx, &[key]).await?;
        return Ok(Some(Outcome::Kept));
    };
    let row: Option<(Uuid, Uuid, bool)> = sqlx::query_as(
        "SELECT id, space_id, deleted_at IS NOT NULL FROM notes.note WHERE number = $1",
    )
    .bind(number)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((id, space, false)) = row else {
        drop_tags(tx, &[key]).await?;
        return Ok(Some(Outcome::Kept));
    };
    // The tree lock first (as every hierarchy writer), then the documents' barriers and the rows.
    page_sql::lock_tree(tx, &[space]).await?;
    let ids = page_sql::live_subtree(tx, id, MAX_SUBTREE).await?;
    for note in &ids {
        barrier(tx, *note).await?;
    }
    page_sql::lock_rows(tx, &ids).await?;
    // Every live page of the subtree must be an unedited demo page; the row of the subject's own
    // tag is part of it.
    let sql = format!(
        "SELECT n.number, d.entity_key IS NOT NULL AND n.version = d.version \
            AND {DOC_SEQ} = COALESCE(d.doc_seq, 0) AS untouched, n.id = $2 AS subject \
         FROM notes.note n \
         LEFT JOIN notes.demo_record d ON d.entity_key = '{PREFIX}-' || n.number \
         WHERE n.id = ANY($1) AND n.deleted_at IS NULL"
    );
    let rows: Vec<(i64, bool, bool)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids.clone())
        .bind(id)
        .fetch_all(&mut **tx)
        .await?;
    let all_untouched = !rows.is_empty()
        && rows.len() == ids.len()
        && rows.iter().all(|(_, untouched, _)| *untouched);
    if !all_untouched {
        drop_tags(tx, &[key]).await?;
        return Ok(Some(Outcome::Kept));
    }
    service.trash_in(tx, cx, Which::Id(id), None).await?;
    let keys: Vec<String> = rows
        .iter()
        .map(|(n, _, _)| format!("{PREFIX}-{n}"))
        .collect();
    let dropped = drop_tags(tx, &keys).await?;
    Ok(Some(Outcome::Removed(
        u32::try_from(dropped.max(1)).unwrap_or(u32::MAX),
    )))
}

/// How many tags the module holds (every tagged page, whether or not it was later trashed or
/// edited).
///
/// # Errors
/// `Unavailable` while the purge fence is set, or a store failure.
pub async fn demo_status(deps: &NotesDeps) -> Result<u64, NotesError> {
    let cx = Ctx::system("notes.demo", deps.clock.clone());
    let mut tx = begin(deps, &cx).await.map_err(failed)?;
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.demo_record")
        .fetch_one(&mut *tx)
        .await
        .map_err(store)?;
    tx.rollback().await.map_err(store)?;
    Ok(u64::try_from(n).unwrap_or(0))
}
