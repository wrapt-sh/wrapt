//! What the insight passes read of a meeting: participants numbered `p1`.., transcript lines,
//! the header and the entity keys the meeting already links to.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityState, ResolveState};

use crate::deps::MeetingsDeps;
use crate::failure::Failure;
use crate::insights::prompt::{HeaderFacts, LineFacts, ParticipantFacts, Speaker, local_when};
use crate::meeting::MeetingRow;

/// A participant row as the pass numbers it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct PRow {
    pub id: Uuid,
    pub display_name: String,
    pub email: Option<String>,
    pub user_id: Option<Uuid>,
    pub internal: bool,
    pub role: String,
}

/// The meeting's people, organiser first, then colleagues, by name: `p1` is index 0. The order
/// is the same in every step, so ids written by the model in one step mean the same in another.
pub(crate) async fn participant_rows(tx: &mut Tx, meeting: Uuid) -> Result<Vec<PRow>, Failure> {
    Ok(sqlx::query_as(
        "SELECT id, display_name, email, user_id, internal, role FROM meetings.participant \
         WHERE meeting_id = $1 AND NOT is_room \
         ORDER BY (role = 'organiser') DESC, internal DESC, lower(display_name), email, id",
    )
    .bind(meeting)
    .fetch_all(&mut **tx)
    .await?)
}

pub(crate) fn participant_id(index: usize) -> String {
    format!("p{}", index + 1)
}

/// The segment times by number.
pub(crate) async fn segment_times(
    tx: &mut Tx,
    transcript: Uuid,
) -> Result<BTreeMap<i64, (i64, i64)>, Failure> {
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(
        "SELECT seq, start_ms, end_ms FROM meetings.transcript_segment WHERE transcript_id = $1",
    )
    .bind(transcript)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().map(|(s, a, b)| (s, (a, b))).collect())
}

/// Everything Pass A is given.
pub(crate) struct Loaded {
    pub header: HeaderFacts,
    pub participants: Vec<ParticipantFacts>,
    pub lines: Vec<LineFacts>,
    pub segments: i64,
    pub meeting_date: jiff::civil::Date,
    pub context: Vec<(String, String)>,
    /// The previous occurrence's open items, when its audience covers this meeting's.
    pub previous: Vec<crate::insights::prompt::PreviousItemFacts>,
}

#[derive(sqlx::FromRow)]
struct SegRow {
    seq: i64,
    start_ms: i64,
    text: String,
    participant_id: Option<Uuid>,
    speaker: Option<String>,
}

pub(crate) async fn load(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    row: &MeetingRow,
    transcript: Uuid,
    now: wrapt_core::Timestamp,
) -> Result<Loaded, Failure> {
    let people = participant_rows(tx, row.id).await?;
    let mut participants = Vec::with_capacity(people.len());
    let mut index: HashMap<Uuid, String> = HashMap::new();
    for (i, p) in people.iter().enumerate() {
        let handle = match p.user_id {
            Some(u) => deps
                .identity
                .user(UserId::from_uuid(u))
                .await?
                .map(|u| u.handle),
            None => None,
        };
        let id = participant_id(i);
        index.insert(p.id, id.clone());
        let name = if p.display_name.trim().is_empty() {
            p.email.clone().unwrap_or_else(|| id.clone())
        } else {
            p.display_name.clone()
        };
        participants.push(ParticipantFacts {
            id,
            name,
            internal: p.internal,
            handle,
            role: p.role.clone(),
        });
    }
    let segs: Vec<SegRow> = sqlx::query_as(
        "SELECT s.seq, s.start_ms, s.text, sp.participant_id, \
                COALESCE(NULLIF(sp.display_override, ''), sp.label) AS speaker \
         FROM meetings.transcript_segment s \
         LEFT JOIN meetings.transcript_speaker sp ON sp.id = s.speaker_id \
         WHERE s.transcript_id = $1 ORDER BY s.seq",
    )
    .bind(transcript)
    .fetch_all(&mut **tx)
    .await?;
    let lines: Vec<LineFacts> = segs
        .iter()
        .map(|s| LineFacts {
            seq: s.seq,
            start_ms: s.start_ms,
            speaker: match s.participant_id.and_then(|p| index.get(&p).cloned()) {
                Some(id) => Speaker::Participant(id),
                None => Speaker::Named(s.speaker.clone().unwrap_or_else(|| "Other".to_owned())),
            },
            text: s.text.clone(),
        })
        .collect();
    let started: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT started_at FROM meetings.transcript WHERE id = $1")
            .bind(transcript)
            .fetch_one(&mut **tx)
            .await?;
    let at = row
        .actual_start
        .or(row.scheduled_start)
        .or(started)
        .or(row.held_at)
        .unwrap_or(now)
        .as_jiff();
    let zone = match row.timezone.clone() {
        Some(z) => Some(z),
        None => match row.owner_user_id {
            Some(u) => deps
                .identity
                .user(UserId::from_uuid(u))
                .await?
                .map(|u| u.timezone),
            None => None,
        },
    };
    let (when, date, _) = local_when(at, zone.as_deref());
    // The entities this meeting already links to: the previous run's mentions.
    let refs: Vec<(String, Uuid)> = sqlx::query_as(
        "SELECT ref, entity_id FROM meetings.mention WHERE meeting_id = $1 AND current ORDER BY ref",
    )
    .bind(row.id)
    .fetch_all(&mut **tx)
    .await?;
    let meeting_acl = crate::meeting::acl_from_db(tx, row).await?;
    let titles = titles_of(deps, tx, row.id, &meeting_acl, &refs).await?;
    let mut names = crate::access::People::new(&deps.identity);
    let previous = crate::series::followups::for_pass_a(tx, row, &meeting_acl, &mut names).await?;
    Ok(Loaded {
        header: HeaderFacts {
            key: row.key(),
            title: row.title.clone(),
            local_when: when,
            platform: row.platform.clone(),
            kind: row.kind.clone(),
        },
        participants,
        segments: i64::try_from(lines.len()).unwrap_or(i64::MAX),
        lines,
        meeting_date: date,
        context: titles,
        previous,
    })
}

/// The titles of the entities the previous run linked, for those the meeting's audience may
/// still see: an entity that became restricted since is left out of the context (never a
/// failure), as in [`resolve_refs`].
async fn titles_of(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
    meeting_acl: &Acl,
    refs: &[(String, Uuid)],
) -> Result<Vec<(String, String)>, Failure> {
    let keys: BTreeSet<String> = refs.iter().map(|(r, _)| r.clone()).collect();
    let visible = resolve_refs(deps, tx, meeting, meeting_acl, &keys).await?;
    if visible.is_empty() {
        return Ok(Vec::new());
    }
    let parsed: Vec<Ref> = visible.keys().filter_map(|r| r.parse().ok()).collect();
    let resolved = deps
        .graph
        .resolve(tx, &Principal::system(), &parsed)
        .await?;
    let allowed: BTreeSet<Uuid> = visible.values().map(|r| r.id).collect();
    Ok(resolved
        .into_iter()
        .filter(|r| r.id.is_some_and(|id| allowed.contains(&id)))
        .filter_map(|r| {
            let title = r.title?;
            Some((r.reference.to_string(), title))
        })
        .collect())
}

/// An entity key that resolved and may be seen by the meeting's audience.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    pub id: Uuid,
}

/// Resolves keys through the graph as the system and keeps those whose ACL covers the meeting's
/// audience (plan D9: unknown or invisible keys are dropped, never a failure). Keyed by the
/// normalised key as the model wrote it.
pub(crate) async fn resolve_refs(
    deps: &MeetingsDeps,
    tx: &mut Tx,
    meeting: Uuid,
    meeting_acl: &Acl,
    keys: &BTreeSet<String>,
) -> Result<HashMap<String, Resolved>, Failure> {
    let mut parsed: Vec<(String, Ref)> = Vec::new();
    for key in keys {
        if let Ok(r) = key.parse::<Ref>() {
            parsed.push((key.clone(), r));
        }
    }
    if parsed.is_empty() {
        return Ok(HashMap::new());
    }
    let refs: Vec<Ref> = parsed.iter().map(|(_, r)| r.clone()).collect();
    let resolved = deps.graph.resolve(tx, &Principal::system(), &refs).await?;
    let ids: Vec<Uuid> = resolved.iter().filter_map(|r| r.id).collect();
    let acls = deps.graph.entity_acl_any(tx, &ids).await?;
    // The system resolves keys across projects: an entity of another project than the meeting's
    // is dropped here, so neither the model's context nor a stored link reaches across projects
    // (ADR-0112). A side without a project (before the backfill) is not compared.
    let project: Option<Uuid> =
        sqlx::query_scalar("SELECT project_id FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let mut out = HashMap::new();
    for ((key, _), r) in parsed.iter().zip(resolved) {
        let usable = matches!(
            r.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        );
        let (Some(id), true) = (r.id, usable) else {
            continue;
        };
        if id == meeting {
            continue;
        }
        let Some(entity) = acls.get(&id) else {
            continue;
        };
        if !matches!(entity.state, EntityState::Active | EntityState::Archived)
            || !crate::acl::audience_covers(&entity.acl, meeting_acl)
            || matches!((project, entity.project_id), (Some(a), Some(b)) if a != b)
        {
            continue;
        }
        out.insert(key.clone(), Resolved { id });
    }
    Ok(out)
}
