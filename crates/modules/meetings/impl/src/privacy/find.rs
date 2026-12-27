//! `find`: what Meetings holds about a subject, by store and relation. It looks in the stores
//! the erasure scrubs, so discovery matches erasure.

use wrapt_privacy_api::{Finding, PrivacyCtx, PrivacyError, SubjectIdentifiers};

use super::needles::Needles;
use super::{MeetingsPrivacy, unavailable};

/// One count: the store, the relation and a query over `$1` emails, `$2` user ids, `$3` person
/// refs, `$4` all patterns, `$5` name patterns and `$6` the other identifiers' patterns.
type Count = (&'static str, &'static str, &'static str);

const COUNTS: &[Count] = &[
    (
        "meetings.participant",
        "participant",
        "SELECT count(*) FROM meetings.participant \
         WHERE email = ANY($1) OR user_id = ANY($2) OR person_ref = ANY($3)",
    ),
    (
        "meetings.meeting",
        "owner",
        "SELECT count(*) FROM meetings.meeting WHERE owner_user_id = ANY($2)",
    ),
    (
        "meetings.meeting",
        "organiser",
        "SELECT count(*) FROM meetings.meeting WHERE lower(organiser_email) = ANY($1)",
    ),
    (
        "meetings.capture",
        "owner",
        "SELECT count(*) FROM meetings.capture \
         WHERE lower(owner_email) = ANY($1) OR owner_user_id = ANY($2)",
    ),
    (
        "meetings.mention",
        "person_ref",
        "SELECT count(*) FROM meetings.mention WHERE ref = ANY($3)",
    ),
    (
        "meetings.meeting",
        "text",
        "SELECT count(*) FROM meetings.meeting WHERE title ILIKE ANY($4)",
    ),
    (
        "meetings.capture",
        "text",
        "SELECT count(*) FROM meetings.capture \
         WHERE summary_md ILIKE ANY($4) OR summary_edited_md ILIKE ANY($4)",
    ),
    (
        "meetings.transcript_segment",
        "text",
        "SELECT count(*) FROM meetings.transcript_segment WHERE text ILIKE ANY($6)",
    ),
    (
        "meetings.transcript_segment",
        "name_match_review",
        "SELECT count(*) FROM meetings.transcript_segment WHERE text ILIKE ANY($5)",
    ),
    (
        "meetings.transcript_speaker",
        "text",
        "SELECT count(*) FROM meetings.transcript_speaker \
         WHERE label ILIKE ANY($6) OR display_override ILIKE ANY($6)",
    ),
    (
        "meetings.transcript_speaker",
        "name_match_review",
        "SELECT count(*) FROM meetings.transcript_speaker \
         WHERE label ILIKE ANY($5) OR display_override ILIKE ANY($5)",
    ),
    (
        "meetings.participant",
        "name_match_review",
        "SELECT count(*) FROM meetings.participant WHERE display_name ILIKE ANY($5) \
           AND NOT (email = ANY($1) OR user_id = ANY($2) OR person_ref = ANY($3))",
    ),
    (
        "meetings.chapter",
        "text",
        "SELECT count(*) FROM meetings.chapter WHERE title ILIKE ANY($4) OR summary ILIKE ANY($4)",
    ),
    (
        "meetings.decision",
        "text",
        "SELECT count(*) FROM meetings.decision WHERE text ILIKE ANY($4)",
    ),
    (
        "meetings.action_item",
        "text",
        "SELECT count(*) FROM meetings.action_item \
         WHERE text ILIKE ANY($4) OR due_phrase ILIKE ANY($4)",
    ),
    (
        "meetings.meeting_draft",
        "text",
        "SELECT count(*) FROM meetings.meeting_draft \
         WHERE title ILIKE ANY($4) OR body_md ILIKE ANY($4)",
    ),
    (
        "meetings.feedback",
        "text",
        "SELECT count(*) FROM meetings.feedback WHERE note ILIKE ANY($4) OR reason ILIKE ANY($4)",
    ),
    (
        "meetings.insight_run",
        "text",
        "SELECT count(*) FROM meetings.insight_run \
         WHERE output::text ILIKE ANY($4) OR stats::text ILIKE ANY($4)",
    ),
    (
        "meetings.calendar_event",
        "text",
        "SELECT count(*) FROM meetings.calendar_event \
         WHERE title ILIKE ANY($4) OR organiser_email ILIKE ANY($4) OR attendees::text ILIKE ANY($4)",
    ),
    (
        "meetings.series",
        "text",
        "SELECT count(*) FROM meetings.series \
         WHERE title ILIKE ANY($4) OR organiser_email ILIKE ANY($4)",
    ),
];

pub(super) async fn find(
    this: &MeetingsPrivacy,
    cx: &PrivacyCtx,
    s: &SubjectIdentifiers,
) -> Result<Vec<Finding>, PrivacyError> {
    let n = Needles::new(s)?;
    let mut tx = this.begin(cx).await?;
    let mut out: Vec<Finding> = Vec::new();
    for (store, relation, sql) in COUNTS {
        let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(*sql))
            .bind(&n.emails)
            .bind(&n.users)
            .bind(&n.person_refs)
            .bind(&n.patterns)
            .bind(&n.name_patterns)
            .bind(&n.id_patterns)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        if count > 0 {
            out.push(Finding {
                store: (*store).to_owned(),
                relation: (*relation).to_owned(),
                count: u64::try_from(count).unwrap_or(0),
            });
        }
    }
    tx.rollback().await.map_err(unavailable)?;
    Ok(out)
}
