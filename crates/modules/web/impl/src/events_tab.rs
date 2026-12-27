//! The Events tab (plan DT5 B3): seen events, virtual events and goal events merged into one
//! table, and the goals with their catalog metrics and what uses them ("Where this data goes").

use std::collections::HashMap;

use jiff::tz::TimeZone;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, SeenEvent, TimeRange};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_web_api::{
    EventRowKind, EventsTab, EventsTabEvent, EventsTabGoal, Goal, GoalDefinition, GoalKind,
    GoalMetricRef, MetricUsageRef, VirtualEvent, VirtualMatch, WebError,
};

use crate::goals;
use crate::reports::{
    Scope, ask, bounds, civil, count, goal_sessions_query, match_trend, query_error, resolve_range,
    wrong_kind,
};
use crate::service::{Service, unavailable};

/// The slugs of the goals that count exactly this event: an event goal without filters.
fn event_goals(goals: &[Goal], event: &str) -> Vec<String> {
    goals
        .iter()
        .filter(|g| {
            g.kind == GoalKind::Event && g.matches.event == event && g.matches.filters.is_empty()
        })
        .map(|g| g.slug.clone())
        .collect()
}

/// The slugs of the goals defined on a virtual event.
fn virtual_goals(goals: &[Goal], slug: &str) -> Vec<String> {
    goals
        .iter()
        .filter(
            |g| matches!(&g.definition, GoalDefinition::VirtualEvent(d) if d.virtual_event == slug),
        )
        .map(|g| g.slug.clone())
        .collect()
}

fn kind_of(name: &str) -> EventRowKind {
    if name.starts_with('$') {
        EventRowKind::Auto
    } else {
        EventRowKind::Custom
    }
}

/// The rows of the Events table: every seen event once (with the goals that count exactly it),
/// the events of event goals nobody fired in the window (zero), and every virtual event with
/// its 7-day count. Most occurrences first, then by name.
pub(crate) fn merge(
    seen: &[SeenEvent],
    virtuals: &[(VirtualEvent, u64)],
    goals: &[Goal],
) -> Vec<EventsTabEvent> {
    let mut rows: Vec<EventsTabEvent> = Vec::new();
    let mut names: HashMap<&str, ()> = HashMap::new();
    for e in seen {
        if names.insert(&e.event, ()).is_some() {
            continue;
        }
        rows.push(EventsTabEvent {
            name: e.event.clone(),
            title: e.event.clone(),
            kind: kind_of(&e.event),
            description: String::new(),
            matches: None,
            count_7d: e.count,
            first_seen: Some(e.first_seen),
            last_seen: Some(e.last_seen),
            goals: event_goals(goals, &e.event),
        });
    }
    for g in goals {
        let event = &g.matches.event;
        if g.kind != GoalKind::Event || !g.matches.filters.is_empty() {
            continue;
        }
        if names.insert(event, ()).is_some() {
            continue;
        }
        rows.push(EventsTabEvent {
            name: event.clone(),
            title: event.clone(),
            kind: kind_of(event),
            description: String::new(),
            matches: None,
            count_7d: 0,
            first_seen: None,
            last_seen: None,
            goals: event_goals(goals, event),
        });
    }
    for (v, count) in virtuals {
        rows.push(EventsTabEvent {
            name: v.slug.clone(),
            title: v.name.clone(),
            kind: EventRowKind::Virtual,
            description: v.description.clone(),
            matches: Some(VirtualMatch {
                event: v.event,
                rules: v.rules.clone(),
            }),
            count_7d: *count,
            first_seen: None,
            last_seen: None,
            goals: virtual_goals(goals, &v.slug),
        });
    }
    rows.sort_by(|a, b| {
        b.count_7d
            .cmp(&a.count_7d)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| (a.kind as u8).cmp(&(b.kind as u8)))
    });
    rows
}

/// A read the caller may not make is not an error of the tab: the metric is left out.
fn left_out(error: &AnalyticsError) -> bool {
    matches!(error, AnalyticsError::NotFound | AnalyticsError::Forbidden)
}

impl Service {
    /// The Events tab of a property: events, virtual events, goals, their metrics and usages.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a failed read.
    pub async fn events_tab(&self, cx: &Ctx, property: &str) -> Result<EventsTab, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let tz = TimeZone::get(&prop.timezone).map_err(unavailable)?;

        let mut tx = self.begin(cx).await?;
        let live = goals::live_goals(&mut tx, prop.id).await?;
        let ids: Vec<Uuid> = live.iter().map(|(id, _)| *id).collect();
        let mappings = sqlx::query(
            "SELECT goal_id, unit, metric_key, metric_version FROM web.goal_metric \
             WHERE goal_id = ANY($1) ORDER BY goal_id, unit",
        )
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        drop(tx);
        let virtuals = self.list_virtual_events(cx, property, false).await?.items;

        let goals: Vec<Goal> = live.iter().map(|(_, g)| g.clone()).collect();
        // No analytics store means no events and no counts: what Postgres holds is still listed.
        let store = self.deps.catalog_reads.store_configured();
        let seen = if store {
            self.deps
                .catalog_reads
                .seen_events(cx, &prop.slug)
                .await
                .map_err(query_error)?
        } else {
            Vec::new()
        };

        let sc = Scope {
            prop: &prop,
            filters: &[],
        };
        let last_7d = TimeRange::Last {
            last: "7d".parse().map_err(unavailable)?,
        };
        let mut counted = Vec::new();
        for v in virtuals {
            if !store {
                counted.push((v, 0));
                continue;
            }
            let result = ask(
                self.deps.query.as_ref(),
                cx,
                match_trend(&sc, &v.matches, last_7d.clone()),
            )
            .await?;
            let wrapt_analytics_api::AdHocResult::Trend { series, .. } = result else {
                return Err(wrong_kind("trend"));
            };
            let total = series
                .iter()
                .flat_map(|s| &s.points)
                .map(|p| count(p.value))
                .sum();
            counted.push((v, total));
        }

        let today = cx.now().as_jiff().to_zoned(tz.clone()).date();
        let range = resolve_range(Some("7d"), None, None, today)?;
        let window = bounds(&tz, civil(range.from), civil(range.to))?;
        let sessions: HashMap<String, u64> = if store {
            let wrapt_analytics_api::AdHocResult::Sessions { rows, .. } = ask(
                self.deps.query.as_ref(),
                cx,
                goal_sessions_query(&sc, window),
            )
            .await?
            else {
                return Err(wrong_kind("sessions"));
            };
            rows.into_iter().map(|r| (r.value, r.sessions)).collect()
        } else {
            HashMap::new()
        };

        let mut by_goal: HashMap<Uuid, Vec<(String, String, u32)>> = HashMap::new();
        for row in &mappings {
            let goal: Uuid = row.try_get("goal_id").map_err(unavailable)?;
            let unit: String = row.try_get("unit").map_err(unavailable)?;
            let key: String = row.try_get("metric_key").map_err(unavailable)?;
            let version: i64 = row.try_get("metric_version").map_err(unavailable)?;
            by_goal
                .entry(goal)
                .or_default()
                .push((unit, key, u32::try_from(version).unwrap_or(0)));
        }
        let mut goal_rows = Vec::new();
        for (id, goal) in &live {
            let mut metrics = Vec::new();
            for (unit, key, version) in by_goal.remove(id).unwrap_or_default() {
                let view = match self.deps.catalog.get(cx, &key).await {
                    Ok(view) => view,
                    Err(e) if left_out(&e) => continue,
                    Err(e) => return Err(query_error(e)),
                };
                let usages = match self.deps.catalog_reads.metric_usages(cx, &key).await {
                    Ok(usages) => usages,
                    Err(e) if left_out(&e) => continue,
                    Err(e) => return Err(query_error(e)),
                };
                metrics.push(GoalMetricRef {
                    key,
                    title: view.name,
                    unit,
                    version,
                    usages: usages
                        .items
                        .into_iter()
                        .map(|u| MetricUsageRef {
                            key: u.key,
                            title: u.title,
                            kind: u.kind,
                            entity_type: u.entity_type,
                        })
                        .collect(),
                });
            }
            goal_rows.push(EventsTabGoal {
                slug: goal.slug.clone(),
                name: goal.name.clone(),
                kind: goal.kind,
                matches: goal.matches.clone(),
                sessions_7d: sessions.get(&goal.slug).copied().unwrap_or(0),
                metrics,
            });
        }
        goal_rows.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.slug.cmp(&b.slug)));

        Ok(EventsTab {
            property: prop.slug,
            events: merge(&seen, &counted, &goals),
            goals: goal_rows,
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use wrapt_analytics_api::{EventMatch, MatchFilter, MatchOp};
    use wrapt_core::{Timestamp, Version};
    use wrapt_web_api::{
        EventDefinition, PathDefinition, RuleField, VirtualEventBase, VirtualEventDefinition,
        VirtualEventRule,
    };

    use super::*;

    fn at() -> Timestamp {
        Timestamp::from_microsecond(1_000_000).unwrap()
    }

    fn seen(event: &str, count: u64) -> SeenEvent {
        SeenEvent {
            event: event.to_owned(),
            count,
            first_seen: at(),
            last_seen: at(),
        }
    }

    fn goal(slug: &str, definition: GoalDefinition, matches: EventMatch) -> Goal {
        Goal {
            slug: slug.to_owned(),
            name: slug.to_owned(),
            description: String::new(),
            kind: definition.kind(),
            definition,
            matches,
            version: Version::INITIAL,
            created_at: at(),
            created_by: Uuid::nil(),
            updated_at: at(),
            updated_by: Uuid::nil(),
            archived_at: None,
        }
    }

    fn event_goal(slug: &str, event: &str, filtered: bool) -> Goal {
        let filters = if filtered {
            vec![MatchFilter {
                field: "path".into(),
                op: MatchOp::Eq,
                value: "/x".into(),
            }]
        } else {
            Vec::new()
        };
        goal(
            slug,
            GoalDefinition::Event(EventDefinition {
                event: event.to_owned(),
                filters: filters.clone(),
            }),
            EventMatch {
                event: event.to_owned(),
                filters,
            },
        )
    }

    fn virtual_event(slug: &str) -> VirtualEvent {
        VirtualEvent {
            slug: slug.to_owned(),
            name: format!("Name of {slug}"),
            description: "d".into(),
            event: VirtualEventBase::Click,
            rules: vec![VirtualEventRule {
                field: RuleField::DataTrack,
                op: MatchOp::Eq,
                value: "x".into(),
            }],
            matches: EventMatch {
                event: "$click".into(),
                filters: Vec::new(),
            },
            version: Version::INITIAL,
            created_at: at(),
            created_by: Uuid::nil(),
            updated_at: at(),
            updated_by: Uuid::nil(),
            archived_at: None,
        }
    }

    #[test]
    fn a_seen_event_that_is_a_goals_event_shows_once_with_the_goal() {
        let rows = merge(
            &[seen("signup_completed", 4), seen("$pageview", 9)],
            &[],
            &[event_goal("signed_up", "signup_completed", false)],
        );
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["$pageview", "signup_completed"]);
        assert_eq!(rows[0].kind, EventRowKind::Auto);
        assert_eq!(rows[1].kind, EventRowKind::Custom);
        assert_eq!(rows[1].goals, ["signed_up"]);
        assert!(rows[0].goals.is_empty());
    }

    #[test]
    fn goals_with_filters_and_path_goals_do_not_own_an_event() {
        let path = goal(
            "pricing",
            GoalDefinition::Path(PathDefinition {
                pattern: "/pricing".into(),
            }),
            EventMatch {
                event: "$pageview".into(),
                filters: vec![MatchFilter {
                    field: "path".into(),
                    op: MatchOp::Eq,
                    value: "/pricing".into(),
                }],
            },
        );
        let rows = merge(
            &[seen("$pageview", 3), seen("demo_booked", 1)],
            &[],
            &[path, event_goal("big", "demo_booked", true)],
        );
        assert!(rows.iter().all(|r| r.goals.is_empty()), "{rows:?}");
        // No row appears for a filtered goal's event that nobody fired.
        let rows = merge(&[], &[], &[event_goal("big", "demo_booked", true)]);
        assert!(rows.is_empty());
    }

    #[test]
    fn an_unseen_goal_event_is_listed_with_zero_and_virtual_events_are_counted() {
        let toggled = goal(
            "toggled",
            GoalDefinition::VirtualEvent(VirtualEventDefinition {
                virtual_event: "billing_toggle".into(),
            }),
            EventMatch {
                event: "$click".into(),
                filters: Vec::new(),
            },
        );
        let rows = merge(
            &[seen("$click", 10)],
            &[
                (virtual_event("billing_toggle"), 6),
                (virtual_event("a_quiet"), 0),
            ],
            &[event_goal("trial", "trial_started", false), toggled],
        );
        let line: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.count_7d)).collect();
        assert_eq!(
            line,
            [
                ("$click", 10),
                ("billing_toggle", 6),
                ("a_quiet", 0),
                ("trial_started", 0)
            ]
        );
        assert_eq!(rows[1].kind, EventRowKind::Virtual);
        assert_eq!(rows[1].goals, ["toggled"]);
        assert_eq!(rows[1].title, "Name of billing_toggle");
        assert!(rows[1].matches.is_some());
        assert!(rows[1].first_seen.is_none());
        assert!(rows[3].first_seen.is_none());
        assert_eq!(rows[3].goals, ["trial"]);
    }
}
