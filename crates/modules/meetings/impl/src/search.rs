//! The Meetings search provider (plan D16, ADR-0044, contract C12): per meeting one `main`
//! document, `segment` windows of the transcript, one `topic` per chapter and one `decision` per
//! active decision. Keyword search only; there is no embedding. A meeting without imported
//! content, a skipped, purged, merged or not yet classified one has no documents.
//!
//! The access columns come from [`crate::meeting::acl_from_db`], the one ACL function of D11, so
//! a private meeting's documents are restricted to its participants and need `recordings.private`.
//! Reads bypass the module gate so the indexer can reconcile while Meetings is switched off.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_authz::Visibility as AuthzVisibility;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::Acl;
use wrapt_meetings_api::MODULE;
use wrapt_meetings_api::events::{
    MEETING_ACL_CHANGED, MEETING_DELETED, MEETING_RECORDING_SKIPPED, MEETING_SUMMARIZED,
    MEETING_TRANSCRIBED, MEETING_UPDATED,
};
use wrapt_search_api::{
    Anchor, DocAcl, EntityDocs, Part, ProviderError, SearchDoc, SearchProvider, Visibility,
};

use crate::SCHEMA;
use crate::access::display;
use crate::meeting::{self, MeetingRow};
use crate::segments::{Segment, search_windows};

const KIND: &str = "meeting";
// `Prefix::as_str` is not const. The unit test pins this to the API's prefix.
const PREFIXES: &[&str] = &["M"];
/// The events that re-index a meeting (plan D16). Every searchable mutation emits one of them.
pub const SEARCH_TRIGGERS: &[&str] = &[
    MEETING_TRANSCRIBED,
    MEETING_SUMMARIZED,
    MEETING_UPDATED,
    MEETING_ACL_CHANGED,
    MEETING_RECORDING_SKIPPED,
    MEETING_DELETED,
];
/// An entity has at most 200 documents (`wrapt-search`): windows give way first.
const MAX_DOCS: usize = 200;
/// Longest facet name the index keeps.
const FACET_NAME_MAX: usize = 32;

/// The facet that says a person (by user id) took part: `p_` and the last 30 hex digits of the
/// id. The index keeps flat facets only, so each person is one boolean flag.
#[must_use]
pub fn person_facet(user: Uuid) -> String {
    format!("p_{}", &user.simple().to_string()[2..])
}

/// The facet that says a theme or topic applies: `theme_` or `topic_` and the slug, as a facet
/// name (lower case, digits and underscores, at most 32 characters).
#[must_use]
pub fn topic_facet(kind: &str, slug: &str) -> String {
    let body: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let mut name = format!("{kind}_{body}");
    name.truncate(FACET_NAME_MAX);
    name
}

/// The facet that says a CRM company (by key, such as `C-12`) is linked to the meeting:
/// `company_` and the key as a facet name.
#[must_use]
pub fn company_facet(key: &str) -> String {
    topic_facet("company", key)
}

/// The facet that says the meeting belongs to a series: `series_` and the last 25 hex digits of
/// the id (the index keeps names of at most 32 characters; the leading digits of a UUIDv7 are a
/// timestamp).
#[must_use]
pub fn series_facet(id: Uuid) -> String {
    let hex = id.simple().to_string();
    format!("series_{}", &hex[hex.len() - 25..])
}

/// The facet that says a language (`en`, `pt-br`) was spoken: `lang_` and the code as a facet
/// name.
#[must_use]
pub fn language_facet(code: &str) -> String {
    topic_facet("lang", code)
}

/// The module's search provider, reading Meetings rows in its own schema transaction.
#[must_use]
pub fn search_provider(db: Db) -> Arc<dyn SearchProvider> {
    Arc::new(MeetingsSearch { db })
}

struct MeetingsSearch {
    db: Db,
}

fn retryable<T>(_: T) -> ProviderError {
    ProviderError::Retryable("the meetings search store is unavailable".into())
}

fn permanent<T>(_: T) -> ProviderError {
    ProviderError::Permanent("a meeting search row has invalid metadata".into())
}

fn doc_acl(acl: &Acl) -> DocAcl {
    DocAcl {
        visibility: match acl.visibility {
            AuthzVisibility::Org => Visibility::Org,
            AuthzVisibility::Restricted => Visibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_classes: acl.data_class.into_iter().collect(),
    }
}

fn first_span_ms(spans: &Value) -> i64 {
    spans
        .as_array()
        .and_then(|a| a.first())
        .and_then(|s| s.get("start_ms"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn ms(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn day(at: Timestamp) -> String {
    at.as_jiff()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .to_string()
}

#[async_trait]
impl SearchProvider for MeetingsSearch {
    fn module(&self) -> &'static str {
        MODULE
    }

    fn kinds(&self) -> &'static [&'static str] {
        &[KIND]
    }

    fn prefixes(&self) -> &'static [&'static str] {
        PREFIXES
    }

    fn triggers(&self) -> &'static [&'static str] {
        SEARCH_TRIGGERS
    }

    async fn documents(
        &self,
        cx: &Ctx,
        entity_id: Uuid,
    ) -> Result<Option<EntityDocs>, ProviderError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        // While a plugin purge runs (the fence is set) nothing is indexed: a delayed index
        // operation must not rebuild the documents the purge removes (PL5).
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(None);
        }
        let built = build(&mut tx, entity_id).await;
        tx.rollback().await.map_err(retryable)?;
        built
    }

    async fn list_ids(
        &self,
        cx: &Ctx,
        kind: &str,
        after: Option<Uuid>,
        limit: u32,
    ) -> Result<Vec<Uuid>, ProviderError> {
        if kind != KIND {
            return Ok(Vec::new());
        }
        let mut tx = Tx::begin(&self.db, SCHEMA, cx).await.map_err(retryable)?;
        if crate::fence::is_set(&mut tx).await.map_err(retryable)? {
            tx.rollback().await.map_err(retryable)?;
            return Ok(Vec::new());
        }
        let ids = sqlx::query_scalar(
            "SELECT m.id FROM meetings.meeting m \
             WHERE m.merged_into IS NULL AND m.deleted_at IS NULL AND m.purged_at IS NULL \
               AND m.record_decision <> 'skip' AND m.insights_state <> 'awaiting_classification' \
               AND EXISTS (SELECT 1 FROM meetings.capture c \
                           WHERE c.meeting_id = m.id AND (c.status = 'imported' OR c.content_kept)) \
               AND ($1::uuid IS NULL OR m.id > $1) ORDER BY m.id LIMIT $2",
        )
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&mut *tx)
        .await
        .map_err(retryable)?;
        tx.rollback().await.map_err(retryable)?;
        Ok(ids)
    }
}

#[derive(sqlx::FromRow)]
struct PersonRow {
    display_name: String,
    email: Option<String>,
    user_id: Option<Uuid>,
}

#[allow(clippy::too_many_lines)]
async fn build(tx: &mut Tx, id: Uuid) -> Result<Option<EntityDocs>, ProviderError> {
    let row: Option<MeetingRow> = sqlx::query_as(
        "SELECT * FROM meetings.meeting WHERE id = $1 AND merged_into IS NULL \
         AND deleted_at IS NULL AND purged_at IS NULL",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(retryable)?;
    let Some(row) = row else { return Ok(None) };
    if row.record_decision == "skip" || !row.classified() {
        return Ok(None);
    }
    if !meeting::has_content(tx, id).await.map_err(retryable)? {
        return Ok(None);
    }
    let acl = meeting::acl_from_db(tx, &row).await.map_err(retryable)?;
    let acl = doc_acl(&acl);

    let people: Vec<PersonRow> = sqlx::query_as(
        "SELECT display_name, email, user_id FROM meetings.participant \
         WHERE meeting_id = $1 AND NOT is_room ORDER BY internal DESC, lower(display_name), id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;

    let summary: Option<String> = match row.primary_capture_id {
        Some(capture) => sqlx::query_scalar(
            "SELECT COALESCE(summary_edited_md, summary_md) FROM meetings.capture \
             WHERE id = $1 AND (status = 'imported' OR content_kept)",
        )
        .bind(capture)
        .fetch_optional(&mut **tx)
        .await
        .map_err(retryable)?
        .flatten(),
        None => None,
    };
    let decisions: Vec<(String, Value)> = sqlx::query_as(
        "SELECT text, evidence_spans FROM meetings.decision \
         WHERE meeting_id = $1 AND state = 'active' AND text <> '' ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;
    let items: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM meetings.action_item WHERE meeting_id = $1 \
         AND state IN ('suggested', 'accepted', 'external') AND text <> '' ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;
    let topics: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT t.kind, t.slug, t.name FROM meetings.meeting_topic mt \
         JOIN meetings.topic t ON t.id = mt.topic_id WHERE mt.meeting_id = $1 \
         ORDER BY (t.kind = 'theme') DESC, t.position, t.name",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;
    let companies: Vec<String> = sqlx::query_scalar(
        "SELECT company_ref FROM meetings.meeting_company WHERE meeting_id = $1 ORDER BY company_ref",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;
    let languages: Option<Vec<String>> =
        sqlx::query_scalar("SELECT languages FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(retryable)?;
    let open_items: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM meetings.meeting m WHERE m.id = $1",
        crate::read::OPEN_ITEM
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(retryable)?;
    let mentions: Vec<String> = sqlx::query_scalar(
        "SELECT ref FROM meetings.mention WHERE meeting_id = $1 AND current AND linked ORDER BY ref",
    )
    .bind(id)
    .fetch_all(&mut **tx)
    .await
    .map_err(retryable)?;

    // The primary capture's current transcript, its chapters and lines.
    let transcript: Option<Uuid> = match row.primary_capture_id {
        Some(capture) => sqlx::query_scalar(
            "SELECT t.id FROM meetings.transcript t JOIN meetings.capture c ON c.id = t.capture_id \
             WHERE t.capture_id = $1 AND t.is_current \
               AND (c.status = 'imported' OR c.content_kept)",
        )
        .bind(capture)
        .fetch_optional(&mut **tx)
        .await
        .map_err(retryable)?,
        None => None,
    };
    let (chapters, lines) = match transcript {
        Some(t) => {
            let chapters: Vec<(String, i64, Option<String>)> = sqlx::query_as(
                "SELECT title, start_ms, summary FROM meetings.chapter WHERE transcript_id = $1 \
                 ORDER BY seq",
            )
            .bind(t)
            .fetch_all(&mut **tx)
            .await
            .map_err(retryable)?;
            let lines: Vec<(i64, i64, i64, String, String)> = sqlx::query_as(
                "SELECT s.seq, s.start_ms, s.end_ms, s.text, \
                        COALESCE(NULLIF(btrim(sp.display_override), ''), \
                                 NULLIF(btrim(p.display_name), ''), sp.label, 'Other participant') \
                 FROM meetings.transcript_segment s \
                 LEFT JOIN meetings.transcript_speaker sp ON sp.id = s.speaker_id \
                 LEFT JOIN meetings.participant p ON p.id = sp.participant_id \
                 WHERE s.transcript_id = $1 ORDER BY s.seq",
            )
            .bind(t)
            .fetch_all(&mut **tx)
            .await
            .map_err(retryable)?;
            (chapters, lines)
        }
        None => (Vec::new(), Vec::new()),
    };

    let at = row
        .actual_start
        .or(row.scheduled_start)
        .unwrap_or(row.created_at);
    let mut facets = serde_json::Map::new();
    facets.insert("platform".into(), row.platform.clone().into());
    facets.insert("kind".into(), row.kind.clone().into());
    facets.insert("category".into(), row.category.clone().into());
    let date = day(at);
    facets.insert("month".into(), date[..7].to_owned().into());
    facets.insert("date".into(), date.into());
    for user in people.iter().filter_map(|p| p.user_id) {
        facets.insert(person_facet(user), true.into());
    }
    for (kind, slug, _) in &topics {
        let prefix = if kind == "theme" { "theme" } else { "topic" };
        facets.insert(topic_facet(prefix, slug), true.into());
    }
    for key in &companies {
        facets.insert(company_facet(key), true.into());
    }
    if let Some(series) = row.series_id {
        facets.insert(series_facet(series), true.into());
    }
    for code in languages.iter().flatten() {
        facets.insert(language_facet(code), true.into());
    }
    facets.insert("open_items".into(), open_items.into());
    let affinity: Vec<Uuid> = row
        .owner_user_id
        .into_iter()
        .chain(people.iter().filter_map(|p| p.user_id))
        .collect();

    let finish = |mut doc: SearchDoc| {
        doc.facets = facets.clone();
        doc.acl = acl.clone();
        doc.affinity = affinity.clone();
        doc.occurred_at = Some(at);
        doc
    };

    // main
    let mut body = String::new();
    let mut push = |text: &str| {
        if !text.trim().is_empty() {
            if !body.is_empty() {
                body.push_str("\n\n");
            }
            body.push_str(text.trim());
        }
    };
    if let Some(summary) = &summary {
        push(summary);
    }
    for (text, _) in &decisions {
        push(text);
    }
    for text in &items {
        push(text);
    }
    push(
        &people
            .iter()
            .map(|p| display(&p.display_name, p.email.as_deref()))
            .collect::<Vec<_>>()
            .join(", "),
    );
    push(
        &topics
            .iter()
            .map(|t| t.2.as_str())
            .collect::<Vec<_>>()
            .join(", "),
    );
    let mut keywords = vec![row.key()];
    keywords.extend(mentions);
    keywords.extend(people.iter().filter_map(|p| p.email.clone()));
    let main = SearchDoc::main(row.title.clone(), DocAcl::org())
        .with_body(body)
        .with_keywords(keywords);
    let mut docs = vec![finish(main)];

    for (title, start_ms, summary) in &chapters {
        let doc = SearchDoc::main(title.clone(), DocAcl::org())
            .with_part(
                Part::Topic,
                Some(Anchor::Topic {
                    t_ms: ms(*start_ms),
                }),
            )
            .with_subtitle(row.title.clone())
            .with_body(summary.clone().unwrap_or_default());
        docs.push(finish(doc));
    }
    for (text, spans) in &decisions {
        let doc = SearchDoc::main(text.clone(), DocAcl::org())
            .with_part(
                Part::Decision,
                Some(Anchor::Decision {
                    t_ms: ms(first_span_ms(spans)),
                }),
            )
            .with_subtitle(row.title.clone());
        docs.push(finish(doc));
    }
    let segments: Vec<Segment> = lines
        .into_iter()
        .map(|(seq, start_ms, end_ms, text, speaker)| Segment {
            seq,
            start_ms,
            end_ms,
            speaker,
            text,
        })
        .collect();
    let chapter_starts: Vec<i64> = chapters.iter().map(|c| c.1).collect();
    let room = MAX_DOCS.saturating_sub(docs.len());
    let windows = search_windows(&segments, &chapter_starts);
    if windows.len() > room {
        tracing::warn!(
            meeting = %row.key(),
            windows = windows.len(),
            kept = room,
            "a transcript has more search windows than an entity may have"
        );
    }
    for w in windows.into_iter().take(room) {
        let doc = SearchDoc::main(row.title.clone(), DocAcl::org())
            .with_part(
                Part::Segment,
                Some(Anchor::Segment {
                    t_ms: ms(w.start_ms),
                    end_ms: ms(w.end_ms),
                    // CRM people (M1) give speakers references; until then there is none.
                    speaker: None,
                }),
            )
            .with_subtitle(w.speaker.unwrap_or_default())
            .with_body(w.text);
        docs.push(finish(doc));
    }

    Ok(Some(EntityDocs {
        reference: row.key().parse().map_err(permanent)?,
        kind: KIND.into(),
        source_version: row.version,
        updated_at: row.updated_at,
        docs,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prefix_text_is_the_modules_prefix() {
        assert_eq!(PREFIXES, [wrapt_meetings_api::PREFIX.as_str()]);
    }

    /// The search service drops documents carrying the home project's CRM data for share-only
    /// readers by this prefix list (PJ4S follow-up): the company facet must be on it.
    #[test]
    fn the_company_facet_is_a_home_only_facet() {
        assert!(
            wrapt_graph::sql::HOME_ONLY_FACET_PREFIXES
                .iter()
                .any(|prefix| company_facet("C-7").starts_with(prefix))
        );
    }

    #[test]
    fn facet_names_fit_the_index() {
        let name = person_facet(Uuid::now_v7());
        assert_eq!(name.len(), 32);
        assert!(name.starts_with("p_"));
        assert_eq!(
            topic_facet("theme", "Pricing & Packaging"),
            "theme_pricing___packaging"
        );
        assert!(topic_facet("topic", &"x".repeat(80)).len() <= 32);
    }
}
