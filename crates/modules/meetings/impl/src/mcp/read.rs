//! The handlers of the Meetings tools: they call the service the REST routes use, shape the
//! answer compactly and keep every complete result within the character budget.

use std::future::Future;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::{Ctx, Date};
use wrapt_mcp_api::{ToolCall, ToolError, untrusted::untrusted};
use wrapt_meetings_api::dto::{
    ActionItemRow, ActionItemsQuery, ListMeetings, MeetingDetail, MeetingSummary, TranscriptQuery,
};
use wrapt_meetings_api::{CaptureId, MeetingsError, MeetingsService};
use wrapt_search_api::{
    FacetCondition, FacetFilter, FacetOp, Group, Mode, SearchRequest, SearchResults,
};

use super::{Cells, args, shape};
use crate::read::{DecisionRow, DecisionsQuery};
use crate::search::{company_facet, language_facet, person_facet, series_facet, topic_facet};
use crate::service::Service;

/// A transcript window.
const WINDOW_MS: i64 = 15 * 60 * 1000;
/// The longest date range the search tool turns into facet values (the index allows 50).
const MAX_DAYS: i64 = 50;
/// Lines a window asks the service for.
const LINES_MAX: u32 = 2000;
/// Characters of summary and chapter text a first `get` keeps, before the budget halves it.
const SUMMARY_CHARS: usize = 16_000;
/// Items per list in `get`.
const LIST_CAP: usize = 100;

fn parse<T: DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone())
        .map_err(|_| shape::invalid("the arguments do not match the input schema"))
}

fn limit_of(raw: Option<u32>) -> Result<u16, ToolError> {
    let limit = raw.unwrap_or(20);
    if (1..=100).contains(&limit) {
        u16::try_from(limit).map_err(|_| shape::internal())
    } else {
        Err(shape::invalid("limit must be 1 to 100"))
    }
}

fn cursor_of(raw: Option<String>) -> Option<Cursor> {
    raw.map(Cursor::new)
}

fn hms(ms: i64) -> String {
    let total = ms.max(0) / 1000;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total / 60 % 60,
        total % 60
    )
}

fn cut(text: &str, max: usize) -> (String, bool) {
    match text.char_indices().nth(max) {
        Some((at, _)) => (text[..at].to_owned(), true),
        None => (text.to_owned(), false),
    }
}

/// The `me` or user id of a filter.
fn user_of(text: &str, cx: &Ctx, what: &str) -> Result<Uuid, ToolError> {
    let text = text.trim();
    if text == "me" {
        return Ok(cx.principal().user_id.as_uuid());
    }
    text.parse()
        .map_err(|_| shape::invalid(&format!("{what} must be me or a user id")))
}

/// Pages a list until its complete JSON fits the budget: a page that is too large is fetched
/// again from the same position with half the limit, so the cursor always follows the rows
/// that were kept.
async fn fit<T, F, Fut>(limit: u16, fetch: F, row: impl Fn(&T) -> Value) -> Result<Value, ToolError>
where
    F: Fn(u16) -> Fut,
    Fut: Future<Output = Result<Page<T>, MeetingsError>>,
{
    let mut limit = limit;
    loop {
        let page = fetch(limit).await?;
        let items: Vec<Value> = page.items.iter().map(&row).collect();
        let value = json!({
            "items": items,
            "next_cursor": page.next_cursor.as_ref().map(Cursor::as_str),
            "truncated": page.next_cursor.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(value);
        }
        if page.items.len() <= 1 {
            return Err(shape::too_large());
        }
        limit = u16::try_from(page.items.len() / 2).map_err(|_| shape::internal())?;
    }
}

// ---- search --------------------------------------------------------------------------------

fn condition(field: &str, op: FacetOp, value: Value) -> FacetCondition {
    FacetCondition {
        field: field.to_owned(),
        op,
        value,
    }
}

fn facets_of(input: &args::Search, cx: &Ctx) -> Result<Option<FacetFilter>, ToolError> {
    let mut and = Vec::new();
    if let Some(kind) = input.kind {
        and.push(condition("kind", FacetOp::Eq, json!(kind.as_str())));
    }
    if let Some(category) = input.category {
        and.push(condition("category", FacetOp::Eq, json!(category.as_str())));
    }
    if let Some(platform) = input.platform {
        and.push(condition("platform", FacetOp::Eq, json!(platform.as_str())));
    }
    if let Some(who) = &input.participant {
        let user = user_of(who, cx, "participant")?;
        and.push(condition(&person_facet(user), FacetOp::Eq, json!(true)));
    }
    if let Some(slug) = &input.theme {
        and.push(condition(
            &topic_facet("theme", slug),
            FacetOp::Eq,
            json!(true),
        ));
    }
    if let Some(slug) = &input.topic {
        and.push(condition(
            &topic_facet("topic", slug),
            FacetOp::Eq,
            json!(true),
        ));
    }
    if let Some(company) = &input.company {
        let key = crate::read::company_key(company)
            .ok_or_else(|| shape::invalid("company must be a key such as C-12"))?;
        and.push(condition(&company_facet(&key), FacetOp::Eq, json!(true)));
    }
    if let Some(series) = input.series {
        and.push(condition(&series_facet(series), FacetOp::Eq, json!(true)));
    }
    if let Some(language) = &input.language {
        let code = crate::read::language_code(language)
            .ok_or_else(|| shape::invalid("language must be a code such as en"))?;
        and.push(condition(&language_facet(&code), FacetOp::Eq, json!(true)));
    }
    match (input.from, input.to) {
        (None, None) => {}
        (Some(from), Some(to)) => and.push(condition("date", FacetOp::In, dates(from, to)?)),
        _ => return Err(shape::invalid("from and to go together")),
    }
    Ok((!and.is_empty()).then_some(FacetFilter { and }))
}

/// Every day from `from` to `to`, as the `date` facet's values.
fn dates(from: Date, to: Date) -> Result<Value, ToolError> {
    let (from, to) = (from.as_jiff(), to.as_jiff());
    if to < from {
        return Err(shape::invalid("to is before from"));
    }
    let mut days = Vec::new();
    let mut day = from;
    while day <= to {
        days.push(day.to_string());
        if i64::try_from(days.len()).map_err(|_| shape::internal())? > MAX_DAYS {
            return Err(shape::invalid("the date range is at most 50 days"));
        }
        day = day
            .checked_add(jiff::Span::new().days(1))
            .map_err(|_| shape::invalid("the date range is not valid"))?;
    }
    Ok(json!(days))
}

pub(super) async fn search(cells: &Cells, call: ToolCall) -> Result<Value, ToolError> {
    let input: args::Search = parse(&call)?;
    crate::settings::ensure_enabled(&cells.deps.settings, call.cx.principal())?;
    let mut request = SearchRequest {
        q: input.query.clone(),
        kinds: Some(vec!["meeting".into()]),
        facets: facets_of(&input, &call.cx)?,
        mode: Mode::Lexical,
        group: Group::None,
        limit: Some(u32::from(limit_of(input.limit)?)),
        cursor: input.cursor.clone(),
        project: input.project.clone(),
    };
    loop {
        let found: SearchResults = cells.search.query(&call.cx, request.clone()).await?;
        let hits: Vec<_> = found.groups.iter().flat_map(|g| &g.items).collect();
        let keys: Vec<String> = hits.iter().map(|h| h.reference.clone()).collect();
        let when = crate::read::occurred_at(&cells.deps, &call.cx, &keys).await?;
        let items: Vec<Value> = hits
            .iter()
            .map(|hit| {
                json!({
                    "ref": hit.reference,
                    "title": hit.title,
                    "occurred_at": when.get(&hit.reference),
                    "snippet": hit.snippet.as_deref().map(|text| untrusted(&hit.reference, text)),
                    "anchor": hit.anchor,
                    "score": hit.score,
                })
            })
            .collect();
        let count = items.len();
        let value = json!({
            "items": items,
            "next_cursor": found.next_cursor,
            "truncated": found.truncated || found.next_cursor.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(value);
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        // Again from the same position with a smaller limit: the service then cuts the page and
        // its cursor exactly after the hits kept.
        request.limit = Some(u32::try_from(count / 2).map_err(|_| shape::internal())?);
    }
}

// ---- list ----------------------------------------------------------------------------------

fn meeting_row(m: &MeetingSummary) -> Value {
    json!({
        "key": m.key,
        "title": m.title,
        "scheduled_start": m.scheduled_start,
        "started_at": m.started_at,
        "ended_at": m.ended_at,
        "duration_seconds": m.duration_seconds,
        "platform": m.platform,
        "kind": m.kind,
        "category": m.category,
        "private": m.private,
        "participants": {
            "total": m.participants.total,
            "external": m.participants.external,
            "names": m.participants.people.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
        },
        "import": m.import,
        "insights_state": m.insights_state,
        "version": m.version,
    })
}

pub(super) async fn list(deps: &crate::MeetingsDeps, call: ToolCall) -> Result<Value, ToolError> {
    let input: args::List = parse(&call)?;
    let limit = limit_of(input.limit)?;
    let svc = Service::new(deps.clone());
    let (svc, cx) = (&svc, &call.cx);
    let base = ListMeetings {
        project: input.project,
        kind: input.kind,
        category: input.category.into_iter().collect(),
        platform: input.platform,
        when: input.when,
        participant: input.participant,
        company: input.company,
        series: input.series,
        language: input.language,
        cursor: cursor_of(input.cursor),
        ..ListMeetings::default()
    };
    fit(
        limit,
        |limit| {
            let q = ListMeetings {
                limit: Some(limit),
                ..base.clone()
            };
            async move { svc.list(cx, q).await }
        },
        meeting_row,
    )
    .await
}

// ---- get -----------------------------------------------------------------------------------

fn at_ms(spans: &[wrapt_meetings_api::dto::Span]) -> Option<i64> {
    spans.first().map(|s| s.start_ms)
}

fn detail_json(
    key: &str,
    d: &MeetingDetail,
    summary_chars: usize,
    list_cap: usize,
) -> (Value, bool) {
    let mut cut_any = false;
    let mut shorten = |text: &str, max: usize| {
        let (kept, was_cut) = cut(text, max);
        cut_any |= was_cut;
        kept
    };
    let summary = d.summary.as_ref().map(|s| {
        let body = shorten(s.markdown.as_deref().unwrap_or(""), summary_chars);
        json!({
            "source": s.source,
            "edited_at": s.edited_at,
            "body": untrusted(key, &body),
        })
    });
    let chapters: Vec<Value> = d
        .chapters
        .iter()
        .map(|c| {
            json!({
                "start_ms": c.start_ms,
                "title": untrusted(key, &c.title),
                "summary": c.summary.as_deref().map(|t| untrusted(key, t)),
            })
        })
        .collect();
    let decisions: Vec<Value> = d
        .decisions
        .iter()
        .map(|x| {
            json!({
                "id": x.id,
                "text": untrusted(key, &x.text),
                "state": x.state,
                "edited": x.edited,
                "at_ms": at_ms(&x.evidence),
            })
        })
        .collect();
    let items: Vec<Value> = d
        .action_items
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "text": untrusted(key, &a.text),
                "owner": a.owner.as_ref().map(|p| p.name.clone()),
                "owner_side": a.owner_side,
                "due_date": a.due_date,
                "state": a.state,
                "task_ref": a.task_ref,
                "at_ms": a.evidence_ms,
            })
        })
        .collect();
    let mut limited = |mut rows: Vec<Value>| {
        if rows.len() > list_cap {
            rows.truncate(list_cap);
            cut_any = true;
        }
        rows
    };
    let chapters = limited(chapters);
    let decisions = limited(decisions);
    let items = limited(items);
    let people: Vec<Value> = d
        .people
        .iter()
        .take(list_cap)
        .map(|p| {
            json!({
                "name": p.name,
                "email": p.email,
                "internal": p.internal,
                "role": p.role,
                "attended": p.attended,
            })
        })
        .collect();
    let value = json!({
        "key": d.row.key,
        "title": d.row.title,
        "scheduled_start": d.row.scheduled_start,
        "started_at": d.row.started_at,
        "ended_at": d.row.ended_at,
        "duration_seconds": d.row.duration_seconds,
        "platform": d.row.platform,
        "kind": d.row.kind,
        "category": d.row.category,
        "private": d.row.private,
        "import": d.row.import,
        "insights_state": d.row.insights_state,
        "owner": d.owner.as_ref().map(|p| p.name.clone()),
        "hosted_by_us": d.hosted_by_us,
        "participants": people,
        "summary": summary,
        "chapters": chapters,
        "decisions": decisions,
        "action_items": items,
        "topics": d.topics.iter().map(|t| json!({"slug": t.slug, "name": t.name, "kind": t.kind})).collect::<Vec<_>>(),
        "discussed_in": d.discussed_in.iter().map(|l| json!({"ref": l.reference, "title": l.title})).collect::<Vec<_>>(),
        "version": d.row.version,
    });
    (value, cut_any)
}

pub(super) async fn get(deps: &crate::MeetingsDeps, call: ToolCall) -> Result<Value, ToolError> {
    let input: args::Get = parse(&call)?;
    let detail = Service::new(deps.clone())
        .get(&call.cx, input.key.trim())
        .await?;
    let (mut summary_chars, mut cap) = (SUMMARY_CHARS, LIST_CAP);
    loop {
        let (mut value, was_cut) = detail_json(&detail.row.key, &detail, summary_chars, cap);
        value["truncated"] = json!(was_cut);
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(value);
        }
        if summary_chars <= 200 && cap <= 1 {
            return Err(shape::too_large());
        }
        summary_chars = (summary_chars / 2).max(200);
        if summary_chars <= 200 {
            cap = (cap / 2).max(1);
        }
    }
}

// ---- transcript ----------------------------------------------------------------------------

pub(super) async fn get_transcript(
    deps: &crate::MeetingsDeps,
    call: ToolCall,
) -> Result<Value, ToolError> {
    let input: args::GetTranscript = parse(&call)?;
    let key = input.key.trim().to_owned();
    let from = input.from_ms.unwrap_or(0);
    if from < 0 {
        return Err(shape::invalid("from_ms must not be negative"));
    }
    let to = from + WINDOW_MS - 1;
    let svc = Service::new(deps.clone());
    let capture = input.capture.map(CaptureId::from_uuid);
    // A speaker given by name is looked up in the transcript's own list.
    let speaker =
        match input.speaker.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(text) => match text.parse::<Uuid>() {
                Ok(id) => Some(id),
                Err(_) => {
                    let probe = svc
                        .transcript(
                            &call.cx,
                            &key,
                            TranscriptQuery {
                                capture,
                                limit: Some(1),
                                ..TranscriptQuery::default()
                            },
                        )
                        .await?;
                    let wanted = text.to_lowercase();
                    let found = probe.speakers.iter().find(|s| {
                        s.display_name.to_lowercase() == wanted || s.label.to_lowercase() == wanted
                    });
                    Some(found.map(|s| s.id).ok_or_else(|| {
                        shape::invalid("unknown speaker; use a name from speakers")
                    })?)
                }
            },
        };
    let view = svc
        .transcript(
            &call.cx,
            &key,
            TranscriptQuery {
                capture,
                from_ms: Some(from),
                to_ms: Some(to),
                speaker,
                limit: Some(LINES_MAX),
            },
        )
        .await?;
    // A line that began before the window was in the one before.
    let mut lines: Vec<_> = view
        .segments
        .iter()
        .filter(|s| s.start_ms >= from)
        .collect();
    let mut next = view.next_from_ms;
    if next.is_none() {
        // The first line after the window, if the transcript goes on.
        let probe = svc
            .transcript(
                &call.cx,
                &key,
                TranscriptQuery {
                    capture,
                    from_ms: Some(to + 1),
                    speaker,
                    limit: Some(50),
                    ..TranscriptQuery::default()
                },
            )
            .await?;
        next = probe
            .segments
            .iter()
            .map(|s| s.start_ms)
            .filter(|start| *start > to)
            .min();
    }
    let source = format!("{key}@{}", hms(from));
    let speakers: Vec<Value> = view
        .speakers
        .iter()
        .map(|s| json!({"id": s.id, "name": s.display_name}))
        .collect();
    loop {
        let text = lines
            .iter()
            .map(|s| format!("[{} {}] {}", hms(s.start_ms), s.speaker, s.text))
            .collect::<Vec<_>>()
            .join("\n");
        let value = json!({
            "key": key,
            "capture_id": view.capture_id,
            "version": view.version,
            "from_ms": from,
            "to_ms": to,
            "speakers": speakers,
            "lines": lines.len(),
            "transcript": untrusted(&source, &text),
            "next_from_ms": next,
            "truncated": next.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(value);
        }
        if lines.len() <= 1 {
            return Err(shape::too_large());
        }
        // Keep the first half; the next window starts at the first line dropped.
        let keep = lines.len() / 2;
        next = Some(lines[keep].start_ms);
        lines.truncate(keep);
    }
}

// ---- decisions and action items --------------------------------------------------------------

fn decision_row(r: &DecisionRow) -> Value {
    json!({
        "id": r.decision.id,
        "text": untrusted(&r.meeting, &r.decision.text),
        "meeting": r.meeting,
        "meeting_title": r.meeting_title,
        "meeting_at": r.meeting_at,
        "edited": r.decision.edited,
        "at_ms": at_ms(&r.decision.evidence),
    })
}

pub(super) async fn list_decisions(
    deps: &crate::MeetingsDeps,
    call: ToolCall,
) -> Result<Value, ToolError> {
    let input: args::ListDecisions = parse(&call)?;
    let limit = limit_of(input.limit)?;
    let (deps, cx) = (deps, &call.cx);
    let base = DecisionsQuery {
        project: input.project, // the gateway fills a bound grant's project
        meeting: input.meeting.map(|m| m.trim().to_owned()),
        from: input.from,
        to: input.to,
        cursor: cursor_of(input.cursor),
        limit: None,
    };
    fit(
        limit,
        |limit| {
            let q = DecisionsQuery {
                limit: Some(limit),
                ..base.clone()
            };
            async move { crate::read::decisions(deps, cx, q).await }
        },
        decision_row,
    )
    .await
}

fn action_row(r: &ActionItemRow) -> Value {
    json!({
        "id": r.item.id,
        "text": untrusted(&r.meeting, &r.item.text),
        "owner": r.item.owner.as_ref().map(|p| p.name.clone()),
        "owner_side": r.item.owner_side,
        "due_date": r.item.due_date,
        "state": r.item.state,
        "task_ref": r.item.task_ref,
        "meeting": r.meeting,
        "meeting_title": r.meeting_title,
        "meeting_at": r.meeting_at,
        "at_ms": r.item.evidence_ms,
    })
}

pub(super) async fn list_action_items(
    deps: &crate::MeetingsDeps,
    call: ToolCall,
) -> Result<Value, ToolError> {
    let input: args::ListActionItems = parse(&call)?;
    let limit = limit_of(input.limit)?;
    let svc = Service::new(deps.clone());
    let (svc, cx) = (&svc, &call.cx);
    if let Some(owner) = &input.owner {
        user_of(owner, cx, "owner")?;
    }
    let base = ActionItemsQuery {
        project: input.project, // the gateway fills a bound grant's project
        state: input.state,
        owner: input.owner,
        meeting: input.meeting.map(|m| m.trim().to_owned()),
        from: input.from,
        to: input.to,
        cursor: cursor_of(input.cursor),
        limit: None,
    };
    fit(
        limit,
        |limit| {
            let q = ActionItemsQuery {
                limit: Some(limit),
                ..base.clone()
            };
            async move { svc.action_items(cx, q).await }
        },
        action_row,
    )
    .await
}
