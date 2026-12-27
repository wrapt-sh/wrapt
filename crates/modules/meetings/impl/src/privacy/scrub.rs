//! The per-meeting scrub of a subject's identifiers (CC3 D9): participants and
//! speakers become "External participant #n", every Meetings text and JSON store goes through the
//! Redactor, tasks citing the subject's speech lose their excerpt, and the meeting's captures and
//! calendar links are erasure-locked. All in the caller's transaction, so a crash leaves the
//! meeting either untouched or finished and a rerun finds nothing to do.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_graph::{Access, EntityMetaPatch, GraphError, LinkKey, LinkSource};
use wrapt_privacy_api::PrivacyError;

use super::needles::{Needles, external_label};
use super::unavailable;
use crate::deps::MeetingsDeps;

type R<T> = Result<T, PrivacyError>;

/// What a scrub changed, per store.
#[derive(Debug, Default)]
pub(super) struct Done {
    pub participants: u64,
    pub speakers: u64,
    pub mentions: u64,
    /// Rows rewritten by the Redactor, by store.
    pub redacted: BTreeMap<&'static str, u64>,
    /// Tasks whose excerpt Tasks is owed a clearing for.
    pub cleared: u64,
}

impl Done {
    pub(super) fn changed(&self) -> bool {
        self.participants > 0
            || self.speakers > 0
            || self.mentions > 0
            || self.cleared > 0
            || self.redacted.values().any(|n| *n > 0)
    }

    fn redacted(&mut self, store: &'static str, n: u64) {
        if n > 0 {
            *self.redacted.entry(store).or_default() += n;
        }
    }
}

fn count(n: u64) -> u64 {
    n
}

/// Scrubs one meeting for the subject. The caller has locked the meeting row.
pub(super) async fn scrub_meeting(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    n: &Needles,
) -> R<Done> {
    let mut done = Done::default();
    let (relabelled, mut next) = relabel_participants(tx, meeting, n).await?;
    done.participants = relabelled.len() as u64;
    let subject_speakers =
        relabel_speakers(tx, meeting, n, &relabelled, &mut next, &mut done).await?;

    // Tasks citing the subject's speech or naming them lose their excerpt (through C1, after the
    // commit).
    done.cleared = owe_excerpt_clearing(tx, cx, meeting, n, &subject_speakers).await?;

    // The segments: a mention in anyone's speech is "a person".
    let segments: Vec<(Uuid, i64, String)> = sqlx::query_as(
        "SELECT s.transcript_id, s.seq, s.text FROM meetings.transcript_segment s \
         JOIN meetings.transcript t ON t.id = s.transcript_id \
         WHERE t.meeting_id = $1 AND s.text ILIKE ANY($2)",
    )
    .bind(meeting)
    .bind(&n.patterns)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut rewritten = 0;
    for (transcript, seq, text) in segments {
        if let Some(new) = n.mention(&text) {
            sqlx::query(
                "UPDATE meetings.transcript_segment SET text = $3 \
                 WHERE transcript_id = $1 AND seq = $2",
            )
            .bind(transcript)
            .bind(seq)
            .bind(new)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            rewritten += 1;
        }
    }
    done.redacted("meetings.transcript_segment", count(rewritten));

    // Every other store with text or JSON.
    let m = "meeting_id = $1";
    done.redacted(
        "meetings.capture",
        redact_text(
            tx,
            "capture",
            m,
            meeting,
            &["summary_md", "summary_edited_md"],
            n,
        )
        .await?,
    );
    done.redacted(
        "meetings.chapter",
        redact_text(tx, "chapter", m, meeting, &["title", "summary"], n).await?,
    );
    done.redacted(
        "meetings.decision",
        redact_text(tx, "decision", m, meeting, &["text"], n).await?,
    );
    done.redacted(
        "meetings.action_item",
        redact_text(tx, "action_item", m, meeting, &["text", "due_phrase"], n).await?,
    );
    done.redacted(
        "meetings.meeting_draft",
        redact_text(tx, "meeting_draft", m, meeting, &["title", "body_md"], n).await?,
    );
    done.redacted(
        "meetings.feedback",
        redact_text(tx, "feedback", m, meeting, &["note", "reason"], n).await?,
    );
    done.redacted(
        "meetings.insight_run",
        redact_json(tx, "insight_run", m, meeting, &["output", "stats"], n).await?,
    );
    let linked_events =
        "id IN (SELECT calendar_event_id FROM meetings.calendar_event_link WHERE meeting_id = $1)";
    let events = redact_text(tx, "calendar_event", linked_events, meeting, &["title"], n).await?
        + redact_json(
            tx,
            "calendar_event",
            linked_events,
            meeting,
            &["attendees"],
            n,
        )
        .await?;
    done.redacted("meetings.calendar_event", events);
    let of_series = "id IN (SELECT series_id FROM meetings.meeting WHERE id = $1)";
    done.redacted(
        "meetings.series",
        redact_text(tx, "series", of_series, meeting, &["title"], n).await?,
    );

    // Addresses that are the subject's: the column is emptied.
    let emails = |sql: &'static str| sqlx::query(sql).bind(meeting).bind(&n.emails);
    let owner = emails(
        "UPDATE meetings.capture SET owner_email = NULL \
         WHERE meeting_id = $1 AND lower(owner_email) = ANY($2)",
    )
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    done.redacted("meetings.capture", owner);
    let organiser = emails(
        "UPDATE meetings.meeting SET organiser_email = NULL \
         WHERE id = $1 AND lower(organiser_email) = ANY($2)",
    )
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    done.redacted("meetings.meeting", organiser);
    let cal = emails(
        "UPDATE meetings.calendar_event SET organiser_email = NULL \
         WHERE id IN (SELECT calendar_event_id FROM meetings.calendar_event_link WHERE meeting_id = $1) \
           AND lower(organiser_email) = ANY($2)",
    )
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    done.redacted("meetings.calendar_event", cal);
    let series = emails(
        "UPDATE meetings.series SET organiser_email = NULL \
         WHERE id IN (SELECT series_id FROM meetings.meeting WHERE id = $1) \
           AND lower(organiser_email) = ANY($2)",
    )
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    done.redacted("meetings.series", series);

    done.mentions = drop_mentions(deps, tx, meeting, n).await?;
    done.redacted(
        "meetings.meeting",
        redact_title(deps, tx, meeting, n).await?,
    );
    Ok(done)
}

/// The participant rows that are the subject: by address, user id or person reference, and
/// name-only rows that carry the subject's name. They become "External participant #n", n being
/// per meeting and kept once given. Returns `(participant, n)` and the highest n in use.
async fn relabel_participants(
    tx: &mut Tx,
    meeting: Uuid,
    n: &Needles,
) -> R<(Vec<(Uuid, i32)>, i32)> {
    let rows: Vec<(Uuid, Option<i32>)> = sqlx::query_as(
        "SELECT id, external_n FROM meetings.participant WHERE meeting_id = $1 AND ( \
           email = ANY($2) OR user_id = ANY($3) OR person_ref = ANY($4) \
           OR (email IS NULL AND lower(display_name) = ANY($5))) ORDER BY id",
    )
    .bind(meeting)
    .bind(&n.emails)
    .bind(&n.users)
    .bind(&n.person_refs)
    .bind(&n.names_lower)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut next: i32 = sqlx::query_scalar(
        "SELECT COALESCE(max(external_n), 0) FROM meetings.participant WHERE meeting_id = $1",
    )
    .bind(meeting)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, existing) in rows {
        let number = existing.unwrap_or_else(|| {
            next += 1;
            next
        });
        sqlx::query(
            "UPDATE meetings.participant SET display_name = $2, email = NULL, user_id = NULL, \
               person_ref = NULL, person_name = NULL, external_n = $3, external_key = NULL \
             WHERE id = $1",
        )
        .bind(id)
        .bind(external_label(number))
        .bind(number)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        out.push((id, number));
    }
    Ok((out, next))
}

/// The speakers that are the subject (their participant row, or a label that names them) get the
/// same label as their participant. Returns their ids.
async fn relabel_speakers(
    tx: &mut Tx,
    meeting: Uuid,
    n: &Needles,
    relabelled: &[(Uuid, i32)],
    next: &mut i32,
    done: &mut Done,
) -> R<Vec<Uuid>> {
    type Speaker = (Uuid, Uuid, Option<Uuid>, String, Option<String>);
    let speakers: Vec<Speaker> = sqlx::query_as(
        "SELECT sp.id, sp.transcript_id, sp.participant_id, sp.label, sp.display_override \
         FROM meetings.transcript_speaker sp JOIN meetings.transcript t ON t.id = sp.transcript_id \
         WHERE t.meeting_id = $1 ORDER BY sp.transcript_id, sp.id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let by_participant: HashMap<Uuid, i32> = relabelled.iter().copied().collect();
    let is_subject = |s: &Speaker| {
        s.2.is_some_and(|p| by_participant.contains_key(&p))
            || n.redact(&s.3).is_some()
            || s.4.as_deref().is_some_and(|d| n.redact(d).is_some())
    };
    let mut used: HashSet<(Uuid, String)> = speakers
        .iter()
        .filter(|s| !is_subject(s))
        .map(|s| (s.1, s.3.clone()))
        .collect();
    let mut by_label: HashMap<String, i32> = HashMap::new();
    let mut ids = Vec::new();
    for s in speakers.iter().filter(|s| is_subject(s)) {
        ids.push(s.0);
        let number = match s.2.and_then(|p| by_participant.get(&p)) {
            Some(number) => *number,
            None => *by_label.entry(s.3.to_lowercase()).or_insert_with(|| {
                *next += 1;
                *next
            }),
        };
        let base = external_label(number);
        if s.3 == base && s.4.is_none() {
            used.insert((s.1, base));
            continue;
        }
        let mut label = base.clone();
        let mut k = 1;
        while used.contains(&(s.1, label.clone())) {
            k += 1;
            label = format!("{base} ({k})");
        }
        used.insert((s.1, label.clone()));
        sqlx::query(
            "UPDATE meetings.transcript_speaker SET label = $2, display_override = NULL WHERE id = $1",
        )
        .bind(s.0)
        .bind(label)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        done.speakers += 1;
    }
    Ok(ids)
}

/// Marks the action items whose task owes a clearing of its source excerpt: items citing a
/// segment the subject spoke, and items that name the subject. Tasks is told after the commit.
async fn owe_excerpt_clearing(
    tx: &mut Tx,
    cx: &Ctx,
    meeting: Uuid,
    n: &Needles,
    speakers: &[Uuid],
) -> R<u64> {
    let marked = sqlx::query(
        "UPDATE meetings.action_item a SET c1_pending = 'clear', updated_at = $4 \
         WHERE a.meeting_id = $1 AND a.task_ref IS NOT NULL \
           AND (a.c1_pending IS NULL OR a.c1_pending = 'update') \
           AND (a.text ILIKE ANY($2) OR EXISTS ( \
                SELECT 1 FROM meetings.transcript t \
                JOIN meetings.transcript_segment s ON s.transcript_id = t.id \
                CROSS JOIN LATERAL jsonb_array_elements(a.evidence_spans) sp \
                WHERE t.meeting_id = a.meeting_id AND s.speaker_id = ANY($3) \
                  AND (sp->>'start_ms')::bigint < s.end_ms \
                  AND (sp->>'end_ms')::bigint >= s.start_ms))",
    )
    .bind(meeting)
    .bind(&n.patterns)
    .bind(speakers)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?
    .rows_affected();
    Ok(marked)
}

/// Rewrites the text columns of the rows of `table` in `scope` (a condition over `$1`, the
/// meeting) where the subject occurs. Returns the rows changed.
async fn redact_text(
    tx: &mut Tx,
    table: &str,
    scope: &str,
    meeting: Uuid,
    columns: &[&str],
    n: &Needles,
) -> R<u64> {
    let any = columns
        .iter()
        .map(|c| format!("{c}::text ILIKE ANY($2)"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let select = format!(
        "SELECT id, {} FROM meetings.{table} WHERE ({scope}) AND ({any}) ORDER BY id",
        columns.join(", ")
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(select))
        .bind(meeting)
        .bind(&n.patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let mut changed = 0;
    for row in rows {
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let mut values: Vec<Option<String>> = Vec::with_capacity(columns.len());
        let mut any_new = false;
        for c in columns {
            let old: Option<String> = row.try_get(*c).map_err(unavailable)?;
            match old.as_deref().and_then(|t| n.redact(t)) {
                Some(new) => {
                    any_new = true;
                    values.push(Some(new));
                }
                None => values.push(old),
            }
        }
        if !any_new {
            continue;
        }
        let sets = columns
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c} = ${}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE meetings.{table} SET {sets} WHERE id = $1"
        )))
        .bind(id);
        for v in values {
            q = q.bind(v);
        }
        q.execute(&mut **tx).await.map_err(unavailable)?;
        changed += 1;
    }
    Ok(changed)
}

/// As [`redact_text`] for JSON columns: every string value is redacted, keys and structure stay.
async fn redact_json(
    tx: &mut Tx,
    table: &str,
    scope: &str,
    meeting: Uuid,
    columns: &[&str],
    n: &Needles,
) -> R<u64> {
    let any = columns
        .iter()
        .map(|c| format!("{c}::text ILIKE ANY($2)"))
        .collect::<Vec<_>>()
        .join(" OR ");
    let select = format!(
        "SELECT id, {} FROM meetings.{table} WHERE ({scope}) AND ({any}) ORDER BY id",
        columns.join(", ")
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(select))
        .bind(meeting)
        .bind(&n.patterns)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let mut changed = 0;
    for row in rows {
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let mut values: Vec<Option<Value>> = Vec::with_capacity(columns.len());
        let mut any_new = false;
        for c in columns {
            let mut value: Option<Value> = row.try_get(*c).map_err(unavailable)?;
            if let Some(v) = value.as_mut() {
                any_new |= n.json(v);
            }
            values.push(value);
        }
        if !any_new {
            continue;
        }
        let sets = columns
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c} = ${}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE meetings.{table} SET {sets} WHERE id = $1"
        )))
        .bind(id);
        for v in values {
            q = q.bind(v);
        }
        q.execute(&mut **tx).await.map_err(unavailable)?;
        changed += 1;
    }
    Ok(changed)
}

/// Mention rows that point at the subject's person reference go, with the `discussed_in` link
/// they made.
async fn drop_mentions(deps: &MeetingsDeps, tx: &mut Tx, meeting: Uuid, n: &Needles) -> R<u64> {
    if n.person_refs.is_empty() {
        return Ok(0);
    }
    let linked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT entity_id FROM meetings.mention WHERE meeting_id = $1 AND ref = ANY($2) AND linked",
    )
    .bind(meeting)
    .bind(&n.person_refs)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for entity in linked {
        deps.graph
            .unlink(
                tx,
                Access::System,
                LinkKey {
                    from: entity,
                    to: meeting,
                    kind: "discussed_in".to_owned(),
                    source: LinkSource::System,
                    anchor: None,
                },
            )
            .await
            .map_err(unavailable)?;
    }
    Ok(
        sqlx::query("DELETE FROM meetings.mention WHERE meeting_id = $1 AND ref = ANY($2)")
            .bind(meeting)
            .bind(&n.person_refs)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?
            .rows_affected(),
    )
}

/// The meeting's title, and the graph's copy of it.
async fn redact_title(deps: &MeetingsDeps, tx: &mut Tx, meeting: Uuid, n: &Needles) -> R<u64> {
    let title: String = sqlx::query_scalar("SELECT title FROM meetings.meeting WHERE id = $1")
        .bind(meeting)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    let Some(new) = n.redact(&title) else {
        return Ok(0);
    };
    let new: String = new.chars().take(255).collect();
    sqlx::query("UPDATE meetings.meeting SET title = $2 WHERE id = $1")
        .bind(meeting)
        .bind(&new)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    match deps
        .graph
        .update_entity(
            tx,
            meeting,
            EntityMetaPatch {
                title: Some(new),
                ..EntityMetaPatch::default()
            },
        )
        .await
    {
        Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
        Err(e) => return Err(unavailable(e)),
    }
    Ok(1)
}

/// Locks the meeting's captures and calendar links against a later version of the same note or
/// event. Idempotent.
pub(super) async fn lock(tx: &mut Tx, cx: &Ctx, meeting: Uuid) -> R<()> {
    sqlx::query(
        "UPDATE meetings.capture SET erasure_locked_at = COALESCE(erasure_locked_at, $2) \
         WHERE meeting_id = $1",
    )
    .bind(meeting)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    // The event's own marker outlives the link, which a Delete-mode erasure removes.
    sqlx::query(
        "UPDATE meetings.calendar_event SET erasure_locked_at = COALESCE(erasure_locked_at, $2) \
         WHERE id IN (SELECT calendar_event_id FROM meetings.calendar_event_link WHERE meeting_id = $1)",
    )
    .bind(meeting)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE meetings.calendar_event_link SET erasure_locked_at = COALESCE(erasure_locked_at, $2) \
         WHERE meeting_id = $1",
    )
    .bind(meeting)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}
