//! The campaign calendar (CM7a, plan section 2.2): the campaigns whose bar crosses a date range
//! or that have a marker or a partner pin inside it, with those markers and pins. The range
//! selection is shared with the portfolio (`select_range`).

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Access, CampaignCalendar, CampaignCalendarItem, CampaignCalendarMarker, CampaignCalendarPin,
    CampaignMarkerKind, CampaignPinKind, CampaignRangeQuery, CampaignStatus, CampaignType,
    CampaignsError, Deliverable, WindowKey,
};
use wrapt_core::{Ctx, Date, FieldError, id::UserId};

use super::{Failure, Service, unavailable};
use crate::measure::day_number;
use crate::repo::{self, CampaignRow, PartnerDates, RangeFilter};
use crate::windows::{WindowFacts, date_of, derive};

/// The longest range, in days from `from` to `to`.
const MAX_RANGE_DAYS: i64 = 800;
/// At most this many calendar items.
const MAX_ITEMS: usize = 500;

/// A campaign with its bar and the markers and pins that fall inside the range.
pub(crate) struct Dated {
    pub(crate) row: CampaignRow,
    pub(crate) start: Option<Date>,
    pub(crate) end: Option<Date>,
    pub(crate) markers: Vec<CampaignCalendarMarker>,
    pub(crate) pins: Vec<CampaignCalendarPin>,
}

/// The campaigns in a range.
pub(crate) struct Selected {
    /// The campaigns in range (every campaign without a range), by start then key.
    pub(crate) items: Vec<Dated>,
    /// Readable campaigns that pass the filters and have no start, in range or not.
    pub(crate) undated: u32,
}

fn bad(pointer: &str, message: &str) -> CampaignsError {
    CampaignsError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

/// Checks the range: its order and its length. `required` demands both ends.
pub(crate) fn check_range(
    q: &CampaignRangeQuery,
    required: bool,
) -> Result<(Option<Date>, Option<Date>), CampaignsError> {
    if required {
        for (name, d) in [("/from", q.from), ("/to", q.to)] {
            if d.is_none() {
                return Err(bad(name, "Give the first and the last day of the range."));
            }
        }
    }
    if let (Some(from), Some(to)) = (q.from, q.to) {
        let days = day_number(to) - day_number(from);
        if days < 0 {
            return Err(bad("/to", "The range cannot end before it starts."));
        }
        if days > MAX_RANGE_DAYS {
            return Err(bad("/to", "The range is at most 800 days."));
        }
    }
    Ok((q.from, q.to))
}

fn inside(d: Date, from: Option<Date>, to: Option<Date>) -> bool {
    from.is_none_or(|f| d >= f) && to.is_none_or(|t| d <= t)
}

fn kind_rank(k: CampaignMarkerKind) -> u8 {
    match k {
        CampaignMarkerKind::Launch => 0,
        CampaignMarkerKind::Stop => 1,
        CampaignMarkerKind::Readout => 2,
        CampaignMarkerKind::GoalDue => 3,
    }
}

fn window_label(key: WindowKey) -> &'static str {
    match key {
        WindowKey::Launch30 => "Launch +30 days readout",
        WindowKey::Launch90 => "Launch +90 days readout",
        WindowKey::Stop30 => "Stop +30 days readout",
        WindowKey::Stop90 => "Stop +90 days readout",
    }
}

/// The campaign's own bar: its start (or launch) day and its end (or stop) day.
fn bar(row: &CampaignRow) -> (Option<Date>, Option<Date>) {
    let start = row.start_date.or(row.launched_at.map(date_of));
    let end = row
        .end_date
        .or(row.stopped_at.map(date_of))
        .or(row.completed_at.map(date_of));
    (start, end)
}

/// Every marker of a campaign, inside the range or not: the launch (planned start before it),
/// the stop (planned end before it), the four readout due dates and the goal's due date.
pub(crate) fn markers_of(
    row: &CampaignRow,
    goal_due: Option<Date>,
    today: Date,
) -> Vec<CampaignCalendarMarker> {
    let mut out = Vec::new();
    let launched = row.launched_at.map(date_of);
    if let Some(d) = launched.or(row.start_date) {
        out.push(CampaignCalendarMarker {
            kind: CampaignMarkerKind::Launch,
            date: d,
            label: if launched.is_some() {
                "Launch"
            } else {
                "Planned start"
            }
            .to_owned(),
            window: None,
        });
    }
    let stopped = row.stopped_at.map(date_of);
    let completed = row.completed_at.map(date_of);
    let stop = stopped
        .map(|d| (d, "Stopped"))
        .or(completed.map(|d| (d, "Completed")))
        .or(row.end_date.map(|d| (d, "Planned end")));
    if let Some((d, label)) = stop {
        out.push(CampaignCalendarMarker {
            kind: CampaignMarkerKind::Stop,
            date: d,
            label: label.to_owned(),
            window: None,
        });
    }
    let facts = WindowFacts {
        start: row.start_date,
        launched,
        stopped,
        completed,
    };
    for w in derive(&facts, &[], today) {
        out.push(CampaignCalendarMarker {
            kind: CampaignMarkerKind::Readout,
            date: w.due,
            label: window_label(w.key).to_owned(),
            window: Some(w.key.as_str().to_owned()),
        });
    }
    if let Some(d) = goal_due {
        out.push(CampaignCalendarMarker {
            kind: CampaignMarkerKind::GoalDue,
            date: d,
            label: "Goal due".to_owned(),
            window: None,
        });
    }
    out.sort_by(|a, b| {
        (a.date, kind_rank(a.kind), &a.window).cmp(&(b.date, kind_rank(b.kind), &b.window))
    });
    out
}

fn pin_rank(k: CampaignPinKind) -> u8 {
    match k {
        CampaignPinKind::AccessStart => 0,
        CampaignPinKind::Published => 1,
        CampaignPinKind::AccessExpiry => 2,
    }
}

/// Every pin of a campaign's partners: the day their access starts and expires and the day each
/// deliverable was published. A stored value this build cannot read is skipped.
pub(crate) fn pins_of(partners: &[&PartnerDates]) -> Vec<CampaignCalendarPin> {
    let mut out = Vec::new();
    for p in partners {
        let partner_key = p.id.to_string();
        let pin = |kind, date, label: String| CampaignCalendarPin {
            kind,
            date,
            label,
            partner_key: partner_key.clone(),
        };
        let outlet = if p.outlet.is_empty() {
            "Partner"
        } else {
            &p.outlet
        };
        if let Some(a) = p
            .access
            .clone()
            .and_then(|a| serde_json::from_value::<Access>(a).ok())
        {
            out.push(pin(
                CampaignPinKind::AccessStart,
                a.granted_at,
                format!("Access starts: {outlet}"),
            ));
            if let Some(e) = a.expires_at {
                out.push(pin(
                    CampaignPinKind::AccessExpiry,
                    e,
                    format!("Access expires: {outlet}"),
                ));
            }
        }
        let deliverables: Vec<Deliverable> =
            serde_json::from_value(p.deliverables.clone()).unwrap_or_default();
        for d in deliverables {
            if let Some(on) = d.published_on {
                out.push(pin(
                    CampaignPinKind::Published,
                    on,
                    format!("Published: {}", d.title),
                ));
            }
        }
    }
    out.sort_by(|a, b| {
        (a.date, pin_rank(a.kind), &a.partner_key).cmp(&(b.date, pin_rank(b.kind), &b.partner_key))
    });
    out
}

fn filter_of(q: &CampaignRangeQuery) -> RangeFilter {
    RangeFilter {
        types: q.types.iter().map(|t| t.as_str().to_owned()).collect(),
        statuses: q.statuses.iter().map(|s| s.as_str().to_owned()).collect(),
        owners: q.owners.iter().map(UserId::as_uuid).collect(),
    }
}

impl Service {
    /// The readable campaigns that pass the filters and are in the range: their bar crosses it,
    /// or a marker or a pin falls inside it. Without a range, all of them.
    pub(crate) async fn select_range(
        &self,
        cx: &Ctx,
        q: &CampaignRangeQuery,
        from: Option<Date>,
        to: Option<Date>,
    ) -> Result<Selected, Failure> {
        let ranged = from.is_some() || to.is_some();
        let mut tx = self.begin_read(cx).await?;
        // The requested project filters the rows on its own, independent of authorization (M3).
        let scope = self.in_project(q.project.clone()).collection(cx).await?;
        let rows = repo::range_candidates(&mut tx, cx.principal(), &filter_of(q), &scope).await?;
        if rows.len() > usize::try_from(repo::RANGE_CANDIDATES).unwrap_or(usize::MAX) {
            return Err(bad(
                "/range",
                "Too many campaigns: add a filter or narrow the range.",
            )
            .into());
        }
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        let (goals, partners) = if ranged {
            (
                repo::goal_due_dates(&mut tx, &ids).await?,
                repo::partner_dates(&mut tx, &ids).await?,
            )
        } else {
            (HashMap::new(), Vec::new())
        };
        tx.rollback().await.map_err(Failure::from)?;
        let mut by_campaign: HashMap<Uuid, Vec<&PartnerDates>> = HashMap::new();
        for p in &partners {
            by_campaign.entry(p.campaign_id).or_default().push(p);
        }
        let today = date_of(cx.now());
        let mut undated = 0_u32;
        let mut items = Vec::new();
        for row in rows {
            let (start, end) = bar(&row);
            if start.is_none() {
                undated += 1;
            }
            let (markers, pins) = if ranged {
                let m: Vec<_> = markers_of(&row, goals.get(&row.id).copied(), today)
                    .into_iter()
                    .filter(|m| inside(m.date, from, to))
                    .collect();
                let p: Vec<_> = pins_of(by_campaign.get(&row.id).map_or(&[], Vec::as_slice))
                    .into_iter()
                    .filter(|p| inside(p.date, from, to))
                    .collect();
                (m, p)
            } else {
                (Vec::new(), Vec::new())
            };
            let crosses = start.is_some_and(|s| to.is_none_or(|t| s <= t))
                && end.is_none_or(|e| from.is_none_or(|f| e >= f));
            if !ranged || crosses || !markers.is_empty() || !pins.is_empty() {
                items.push(Dated {
                    row,
                    start,
                    end,
                    markers,
                    pins,
                });
            }
        }
        Ok(Selected { items, undated })
    }

    pub(crate) async fn calendar_in(
        &self,
        cx: &Ctx,
        q: CampaignRangeQuery,
    ) -> Result<CampaignCalendar, Failure> {
        self.module_access(cx, Action::Read)?;
        let (from, to) = check_range(&q, true)?;
        let (Some(from), Some(to)) = (from, to) else {
            return Err(unavailable("range").into());
        };
        let selected = self.select_range(cx, &q, Some(from), Some(to)).await?;
        let mut dated: Vec<Dated> = selected
            .items
            .into_iter()
            .filter(|d| d.start.is_some())
            .collect();
        dated.sort_by_key(|d| (d.start, d.row.number));
        if dated.len() > MAX_ITEMS {
            return Err(bad(
                "/range",
                "More than 500 campaigns: narrow the range or add a filter.",
            )
            .into());
        }
        let owners: Vec<Uuid> = dated.iter().map(|d| d.row.owner_id).collect();
        let people = self.user_refs(owners).await?;
        let mut items = Vec::with_capacity(dated.len());
        for d in dated {
            items.push(CampaignCalendarItem {
                key: d.row.key(),
                name: d.row.name.clone(),
                kind: CampaignType::parse(&d.row.kind).ok_or_else(|| unavailable("type"))?,
                status: CampaignStatus::parse(&d.row.status)
                    .ok_or_else(|| unavailable("status"))?,
                owner: people
                    .get(&d.row.owner_id)
                    .cloned()
                    .ok_or_else(|| unavailable("user"))?,
                start: d.start,
                end: d.end,
                markers: d.markers,
                pins: d.pins,
            });
        }
        Ok(CampaignCalendar {
            from,
            to,
            today: date_of(cx.now()),
            items,
            undated: selected.undated,
        })
    }
}
