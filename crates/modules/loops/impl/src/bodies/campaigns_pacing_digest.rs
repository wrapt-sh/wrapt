//! *Campaigns pacing digest* (CM5 D4): once a week, a note that lists the live campaigns with a
//! planned budget and whether their spend runs ahead of or behind their calendar.
//!
//! Loops never depends on the Campaigns crates (ADR-0106), so the body reads through the tool
//! gateway as the run's agent: `campaigns_list` with the live status, which already carries the
//! planned budget, the spend per currency and the dates. The run's working state keeps keys and
//! numbers only; the note is built from `[[MC-n]]` chips, so no title or owner is copied.
//!
//! * `precondition`: at least one live campaign is readable, else the run ends `skipped`.
//! * `collect`: reads at most [`MAX_PAGES`] pages of live campaigns and computes each pace.
//! * `write`: creates the note in the owner-chosen space through the run writer.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wrapt_core::ErrorCode;
use wrapt_core::time::Timestamp;
use wrapt_loops_api::{ErrorClass, OutputState, RunMode};
use wrapt_mcp_api::{ToolError, ToolInvoker};
use wrapt_notes_api::{CreateNote, SpaceId};

use crate::engine::{BodyNext, RunBody, RunCx, RunError};
use crate::loop_steps;

/// The most pages of live campaigns one run reads.
const MAX_PAGES: usize = 5;
/// The page size asked for.
const PAGE: u32 = 100;
/// Spend that is above this multiple of the elapsed share runs ahead of the calendar.
const AHEAD: f64 = 1.15;
/// Spend that is below this multiple of the elapsed share runs behind.
const BEHIND: f64 = 0.7;

/// The pacing digest body. Register it with `Bodies::add`.
#[derive(Clone)]
pub struct CampaignsPacingDigest {
    tools: Arc<dyn ToolInvoker>,
}

impl std::fmt::Debug for CampaignsPacingDigest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CampaignsPacingDigest")
            .finish_non_exhaustive()
    }
}

impl CampaignsPacingDigest {
    /// A body that reads campaigns through `tools`.
    #[must_use]
    pub fn new(tools: Arc<dyn ToolInvoker>) -> Self {
        Self { tools }
    }
}

/// How a campaign's spend compares with its calendar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pace {
    /// Spend runs ahead of the calendar.
    Ahead,
    /// Spend follows the calendar.
    Steady,
    /// Spend runs behind the calendar.
    Behind,
    /// The campaign has no dates or no planned budget to compare.
    NotComparable,
    /// No spend is entered (none at all, or none in the budget's currency): never read as zero.
    NoSpend,
}

/// One live campaign's numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub(crate) key: String,
    pub(crate) pace: Pace,
    /// Percent of the budget spent, when comparable.
    pub(crate) spent_pct: Option<u32>,
    /// Percent of the calendar elapsed, when comparable.
    pub(crate) elapsed_pct: Option<u32>,
}

struct Params {
    space: SpaceId,
    parent: Option<String>,
}

fn params(cx: &RunCx<'_>) -> Result<Params, RunError> {
    let inputs = &cx.definition().inputs;
    let space = inputs
        .get("space")
        .and_then(Value::as_str)
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .map(SpaceId::from_uuid)
        .ok_or_else(|| RunError::InvalidDefinition("the `space` input is not a space id".into()))?;
    let parent = inputs
        .get("parent")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(Params { space, parent })
}

fn civil(value: Option<&Value>) -> Option<jiff::civil::Date> {
    value?.as_str()?.parse().ok()
}

/// The pace of one `campaigns_list` item at `today`.
pub(crate) fn pace_of(item: &Value, today: jiff::civil::Date) -> Option<Row> {
    let key = item.get("key")?.as_str()?.to_owned();
    let not_comparable = |key: String| Row {
        key,
        pace: Pace::NotComparable,
        spent_pct: None,
        elapsed_pct: None,
    };
    let (Some(start), Some(end)) = (civil(item.get("start")), civil(item.get("end"))) else {
        return Some(not_comparable(key));
    };
    let budget = item.get("budget_planned").filter(|b| b.is_object());
    let Some(budget_minor) = budget
        .and_then(|b| b.get("amount_minor"))
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
    else {
        return Some(not_comparable(key));
    };
    let currency = budget
        .and_then(|b| b.get("currency"))
        .and_then(Value::as_str);
    let total_days = (end - start).get_days();
    if total_days <= 0 {
        return Some(not_comparable(key));
    }
    // No entry in the budget's currency is "no spend entered" (CMP-FR-18, ADR-0107), never a
    // zero; an entry that says zero is a recorded zero. `spend_total` is one figure in the
    // company currency or null; an older list of figures is still read.
    let figures: Vec<&Value> = match item.get("spend_total") {
        Some(Value::Array(rows)) => rows.iter().collect(),
        Some(m) if m.is_object() => vec![m],
        _ => Vec::new(),
    };
    let amounts: Vec<i64> = figures
        .into_iter()
        .filter(|m| m.get("currency").and_then(Value::as_str) == currency)
        .filter_map(|m| m.get("amount_minor").and_then(Value::as_i64))
        .collect();
    if amounts.is_empty() {
        return Some(Row {
            key,
            pace: Pace::NoSpend,
            spent_pct: None,
            elapsed_pct: None,
        });
    }
    let spent: i64 = amounts.iter().sum();
    let elapsed_days = (today - start).get_days().clamp(0, total_days);
    let elapsed = f64::from(elapsed_days) / f64::from(total_days);
    #[allow(clippy::cast_precision_loss)]
    let spent_share = spent as f64 / budget_minor as f64;
    let pace = if elapsed <= 0.0 {
        if spent > 0 { Pace::Ahead } else { Pace::Steady }
    } else if spent_share > elapsed * AHEAD {
        Pace::Ahead
    } else if spent_share < elapsed * BEHIND {
        Pace::Behind
    } else {
        Pace::Steady
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pct = |share: f64| (share * 100.0).round().clamp(0.0, 9999.0) as u32;
    Some(Row {
        key,
        pace,
        spent_pct: Some(pct(spent_share)),
        elapsed_pct: Some(pct(elapsed)),
    })
}

/// The note's Markdown: headings per pace and `[[MC-n]]` chips, no copied titles.
pub(crate) fn markdown(rows: &[Row], today: jiff::civil::Date) -> String {
    let mut out = format!("Campaign pacing on {today}: spend against the calendar.\n");
    for (pace, heading) in [
        (Pace::Ahead, "Spend ahead of the calendar"),
        (Pace::Steady, "On pace"),
        (Pace::Behind, "Spend behind the calendar"),
        (Pace::NoSpend, "No spend entered"),
        (Pace::NotComparable, "No dates or planned budget to compare"),
    ] {
        let section: Vec<&Row> = rows.iter().filter(|r| r.pace == pace).collect();
        if section.is_empty() {
            continue;
        }
        out.push_str(&format!("\n## {heading} ({})\n\n", section.len()));
        for row in section {
            match (row.spent_pct, row.elapsed_pct) {
                (Some(spent), Some(elapsed)) => out.push_str(&format!(
                    "- [[{}]]: {spent}% of the budget spent, {elapsed}% of the time elapsed\n",
                    row.key
                )),
                _ => out.push_str(&format!("- [[{}]]\n", row.key)),
            }
        }
    }
    out
}

fn tool_error(error: &ToolError) -> RunError {
    match error.code {
        ErrorCode::Forbidden | ErrorCode::NotFound => {
            RunError::PermissionRevoked("The owner can no longer read campaigns.".to_owned())
        }
        _ if error.retryable() => {
            RunError::transient(ErrorClass::ExecutorError, "Campaigns is unavailable.")
        }
        _ => RunError::ExecutorError("Campaigns refused the read.".to_owned()),
    }
}

impl CampaignsPacingDigest {
    async fn page(&self, cx: &RunCx<'_>, cursor: Option<&str>) -> Result<Value, RunError> {
        if !cx.deps.module_enabled("campaigns") {
            return Err(cx.deps.module_unavailable("campaigns", "Campaigns"));
        }
        let agent = cx.agent_cx().await?;
        let mut args = json!({"status": ["live"], "limit": PAGE});
        if let Some(cursor) = cursor {
            args["cursor"] = json!(cursor);
        }
        self.tools
            .call(&agent, "campaigns_list", args)
            .await
            .map(|out| out.value)
            .map_err(|e| tool_error(&e))
    }
}

fn today(at: Timestamp) -> jiff::civil::Date {
    at.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date()
}

#[async_trait]
impl RunBody for CampaignsPacingDigest {
    const ID: &'static str = "campaigns_pacing_digest";
    const KIND: &'static str = "loops.execute.campaigns_pacing_digest";
    const STEPS: &'static [&'static str] = loop_steps!["collect", "write"];

    async fn precondition(&self, cx: &RunCx<'_>) -> Result<bool, RunError> {
        params(cx)?;
        let page = self.page(cx, None).await?;
        Ok(page
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|items| !items.is_empty()))
    }

    async fn step(&self, name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
        match name {
            "collect" => {
                let day = today(cx.now());
                let mut rows = Vec::new();
                let mut cursor: Option<String> = None;
                for _ in 0..MAX_PAGES {
                    let page = self.page(cx, cursor.as_deref()).await?;
                    if let Some(items) = page.get("items").and_then(Value::as_array) {
                        rows.extend(items.iter().filter_map(|i| pace_of(i, day)));
                    }
                    cursor = page
                        .get("next_cursor")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if cursor.is_none() {
                        break;
                    }
                }
                cx.log("pacing", json!({"campaigns": rows.len()})).await?;
                cx.set_scratch(serde_json::to_value(&rows).map_err(RunError::store)?)?;
                Ok(BodyNext::Goto("write"))
            }
            "write" => write(cx).await,
            other => Err(RunError::ExecutorError(format!("unknown step `{other}`"))),
        }
    }
}

async fn write(cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
    let p = params(cx)?;
    let rows: Vec<Row> = serde_json::from_value(cx.scratch().clone())
        .map_err(|_| RunError::ExecutorError("The digest has nothing collected.".to_owned()))?;
    let day = today(cx.now());
    let note = CreateNote {
        space_id: p.space,
        parent: p.parent,
        title: Some(format!("Campaign pacing, {day}")),
        icon: None,
        markdown: Some(markdown(&rows, day)),
        attach_to: Vec::new(),
        after: None,
        before: None,
        project: None,
        idempotency_key: None,
    };
    let written = cx.writer().create_note("pacing", note).await?;
    if written.state == OutputState::Failed {
        return Err(RunError::ExecutorError(
            written
                .reason
                .unwrap_or_else(|| "Notes refused the digest.".to_owned()),
        ));
    }
    let ahead = rows.iter().filter(|r| r.pace == Pace::Ahead).count();
    let behind = rows.iter().filter(|r| r.pace == Pace::Behind).count();
    let summary = format!(
        "{} live campaigns, {ahead} ahead, {behind} behind",
        rows.len()
    );
    let result = json!({
        "note": (cx.mode() == RunMode::Normal).then_some(written.target_ref),
        "campaigns": rows.len(),
        "ahead": ahead,
        "behind": behind,
    });
    cx.writer().report(&summary, Some(&result)).await?;
    Ok(BodyNext::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(s: &str) -> jiff::civil::Date {
        s.parse().unwrap()
    }

    fn item(spent: i64) -> Value {
        json!({"key": "MC-1", "start": "2026-11-01", "end": "2026-11-11",
            "budget_planned": {"amount_minor": 100_000, "currency": "USD"},
            "spend_total": {"amount_minor": spent, "currency": "USD"}})
    }

    #[test]
    fn pace_compares_spend_with_the_calendar_in_the_budget_currency() {
        let today = day("2026-11-06");
        assert_eq!(pace_of(&item(50_000), today).unwrap().pace, Pace::Steady);
        assert_eq!(pace_of(&item(80_000), today).unwrap().pace, Pace::Ahead);
        assert_eq!(pace_of(&item(10_000), today).unwrap().pace, Pace::Behind);
        let row = pace_of(&item(50_000), today).unwrap();
        assert_eq!((row.spent_pct, row.elapsed_pct), (Some(50), Some(50)));
    }

    #[test]
    fn a_campaign_without_dates_or_budget_is_not_comparable() {
        let today = day("2026-11-06");
        let no_end = json!({"key": "MC-2", "start": "2026-11-01", "end": null});
        assert_eq!(pace_of(&no_end, today).unwrap().pace, Pace::NotComparable);
        let no_budget = json!({"key": "MC-3", "start": "2026-11-01", "end": "2026-11-11",
            "budget_planned": null, "spend_total": null});
        assert_eq!(
            pace_of(&no_budget, today).unwrap().pace,
            Pace::NotComparable
        );
        assert!(pace_of(&json!({"name": "no key"}), today).is_none());
    }

    #[test]
    fn missing_spend_is_no_spend_entered_and_never_zero() {
        let today = day("2026-11-06");
        // No entries at all, and entries only in another currency: nothing to compare.
        let mut none = item(0);
        none["spend_total"] = Value::Null;
        let mut other = item(0);
        other["spend_total"] = json!({"amount_minor": 5_000, "currency": "EUR"});
        let mut absent = item(0);
        absent.as_object_mut().unwrap().remove("spend_total");
        for campaign in [&none, &other, &absent] {
            let row = pace_of(campaign, today).unwrap();
            assert_eq!(row.pace, Pace::NoSpend);
            assert_eq!(row.spent_pct, None);
        }
        // A recorded zero is a real zero: behind the calendar, 0% spent.
        let zero = pace_of(&item(0), today).unwrap();
        assert_eq!((zero.pace, zero.spent_pct), (Pace::Behind, Some(0)));
        let text = markdown(&[pace_of(&none, today).unwrap()], today);
        assert!(text.contains("No spend entered (1)"), "{text}");
        assert!(!text.contains("0% of the budget"), "{text}");
    }

    #[test]
    fn spend_before_the_start_runs_ahead() {
        let mut early = item(1_000);
        early["start"] = json!("2026-11-10");
        early["end"] = json!("2026-11-20");
        assert_eq!(
            pace_of(&early, day("2026-11-06")).unwrap().pace,
            Pace::Ahead
        );
    }

    #[test]
    fn the_note_lists_chips_by_pace_and_copies_no_title() {
        let rows = [
            pace_of(&item(80_000), day("2026-11-06")).unwrap(),
            pace_of(
                &json!({"key": "MC-9", "name": "Secret launch"}),
                day("2026-11-06"),
            )
            .unwrap(),
        ];
        let text = markdown(&rows, day("2026-11-06"));
        assert!(text.contains("## Spend ahead of the calendar (1)"));
        assert!(text.contains("- [[MC-1]]: 80% of the budget spent, 50% of the time elapsed"));
        assert!(text.contains("- [[MC-9]]\n"));
        assert!(!text.contains("Secret launch"));
    }
}
