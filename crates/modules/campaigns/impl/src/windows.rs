//! Readout windows are derived, not stored (plan decision 3): `launch_30` and `launch_90` count
//! from the launch (or the start date before launch), `stop_30` and `stop_90` from the stop or
//! the completion. A window is `scheduled`, `ready` from its due day on, `taken` by a human
//! readout, or `waived` by a waiver row. A readout counts only for the base date it was recorded
//! under: when the launch or the stop moves, the old readout stays in history and the window is
//! open again. A window cannot be taken or waived before the campaign has launched: until then
//! its base is only the planned start date and it stays `scheduled`.

use uuid::Uuid;
use wrapt_campaigns_api::{ReadoutKind, WindowBase, WindowKey, WindowState};
use wrapt_core::{Date, Timestamp};

/// The dates a campaign's windows count from.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WindowFacts {
    pub(crate) start: Option<Date>,
    pub(crate) launched: Option<Date>,
    pub(crate) stopped: Option<Date>,
    pub(crate) completed: Option<Date>,
}

/// A recorded readout row that takes or waives a window.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Taken {
    pub(crate) key: WindowKey,
    pub(crate) kind: ReadoutKind,
    pub(crate) at: Timestamp,
    pub(crate) id: Uuid,
    /// The base date of the window when this readout was recorded.
    pub(crate) base: Date,
}

/// A derived window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) key: WindowKey,
    pub(crate) base: WindowBase,
    pub(crate) days: i32,
    /// The date the window counts from.
    pub(crate) from: Date,
    /// Whether that date is something that happened (the launch, the stop) and not a plan.
    pub(crate) actual: bool,
    pub(crate) due: Date,
    pub(crate) state: WindowState,
    pub(crate) taken_at: Option<Timestamp>,
    pub(crate) readout_id: Option<Uuid>,
}

/// The UTC calendar day of an instant.
pub(crate) fn date_of(ts: Timestamp) -> Date {
    let day = ts.as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    Date::from_jiff(day).unwrap_or(Date::MIN)
}

pub(crate) fn plus_days(d: Date, days: i32) -> Option<Date> {
    let span = jiff::Span::new().try_days(days).ok()?;
    Date::from_jiff(d.as_jiff().checked_add(span).ok()?).ok()
}

/// The windows whose base date is known, in key order, with their state on `today`.
pub(crate) fn derive(facts: &WindowFacts, taken: &[Taken], today: Date) -> Vec<Window> {
    let launch = facts
        .launched
        .map(|d| (WindowBase::Launch, d, true))
        .or(facts.start.map(|d| (WindowBase::Launch, d, false)));
    let stop = facts
        .stopped
        .map(|d| (WindowBase::Stop, d, true))
        .or_else(|| facts.completed.map(|d| (WindowBase::Completion, d, true)));
    let plan = [
        (WindowKey::Launch30, 30, launch),
        (WindowKey::Launch90, 90, launch),
        (WindowKey::Stop30, 30, stop),
        (WindowKey::Stop90, 90, stop),
    ];
    plan.into_iter()
        .filter_map(|(key, days, base)| {
            let (base, from, actual) = base?;
            let due = plus_days(from, days)?;
            let row = taken
                .iter()
                .find(|t| t.key == key && t.base == from && t.kind != ReadoutKind::AgentDraft);
            let state = match row.map(|t| t.kind) {
                Some(ReadoutKind::Waiver) => WindowState::Waived,
                Some(_) => WindowState::Taken,
                None if actual && today >= due => WindowState::Ready,
                None => WindowState::Scheduled,
            };
            Some(Window {
                key,
                base,
                days,
                from,
                actual,
                due,
                state,
                taken_at: row.map(|t| t.at),
                readout_id: row.map(|t| t.id),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Date {
        s.parse().unwrap()
    }

    fn facts(
        launched: Option<&str>,
        stopped: Option<&str>,
        completed: Option<&str>,
    ) -> WindowFacts {
        WindowFacts {
            start: Some(d("2026-03-01")),
            launched: launched.map(d),
            stopped: stopped.map(d),
            completed: completed.map(d),
        }
    }

    fn states(w: &[Window]) -> Vec<(WindowKey, WindowState, String)> {
        w.iter()
            .map(|w| (w.key, w.state, w.due.to_string()))
            .collect()
    }

    #[test]
    fn before_launch_the_windows_count_from_the_start_date() {
        let w = derive(&facts(None, None, None), &[], d("2026-03-15"));
        assert_eq!(
            states(&w),
            vec![
                (
                    WindowKey::Launch30,
                    WindowState::Scheduled,
                    "2026-03-31".into()
                ),
                (
                    WindowKey::Launch90,
                    WindowState::Scheduled,
                    "2026-05-30".into()
                ),
            ]
        );
        assert!(w.iter().all(|w| w.base == WindowBase::Launch));
    }

    #[test]
    fn the_launch_date_wins_over_the_start_date() {
        let w = derive(&facts(Some("2026-03-10"), None, None), &[], d("2026-03-15"));
        assert_eq!(w[0].due, d("2026-04-09"));
    }

    #[test]
    fn stop_windows_count_from_the_stop_or_else_the_completion() {
        let stopped = derive(
            &facts(Some("2026-03-10"), Some("2026-04-01"), None),
            &[],
            d("2026-04-02"),
        );
        let s30 = stopped.iter().find(|w| w.key == WindowKey::Stop30).unwrap();
        assert_eq!((s30.base, s30.due), (WindowBase::Stop, d("2026-05-01")));
        let completed = derive(
            &facts(Some("2026-03-10"), None, Some("2026-04-20")),
            &[],
            d("2026-04-21"),
        );
        let c90 = completed
            .iter()
            .find(|w| w.key == WindowKey::Stop90)
            .unwrap();
        assert_eq!(
            (c90.base, c90.due),
            (WindowBase::Completion, d("2026-07-19"))
        );
    }

    #[test]
    fn the_due_day_is_ready_and_the_day_before_is_not() {
        let f = facts(Some("2026-03-10"), None, None);
        let before = derive(&f, &[], d("2026-04-08"));
        assert_eq!(before[0].state, WindowState::Scheduled);
        let on = derive(&f, &[], d("2026-04-09"));
        assert_eq!(on[0].state, WindowState::Ready);
        let after = derive(&f, &[], d("2026-12-01"));
        assert!(after.iter().all(|w| w.state == WindowState::Ready));
    }

    #[test]
    fn a_readout_takes_a_window_and_a_waiver_waives_it() {
        let f = facts(Some("2026-03-10"), None, None);
        let at: Timestamp = "2026-04-10T09:00:00Z".parse().unwrap();
        let id = Uuid::now_v7();
        let rows = [
            Taken {
                key: WindowKey::Launch30,
                kind: ReadoutKind::Human,
                at,
                id,
                base: d("2026-03-10"),
            },
            Taken {
                key: WindowKey::Launch90,
                kind: ReadoutKind::Waiver,
                at,
                id,
                base: d("2026-03-10"),
            },
        ];
        let w = derive(&f, &rows, d("2026-04-10"));
        assert_eq!(
            (w[0].state, w[0].readout_id, w[0].taken_at),
            (WindowState::Taken, Some(id), Some(at))
        );
        assert_eq!(w[1].state, WindowState::Waived);
    }

    #[test]
    fn an_agent_draft_does_not_take_a_window() {
        let f = facts(Some("2026-03-10"), None, None);
        let rows = [Taken {
            key: WindowKey::Launch30,
            kind: ReadoutKind::AgentDraft,
            at: "2026-04-10T09:00:00Z".parse().unwrap(),
            id: Uuid::nil(),
            base: d("2026-03-10"),
        }];
        assert_eq!(
            derive(&f, &rows, d("2026-04-10"))[0].state,
            WindowState::Ready
        );
    }

    #[test]
    fn without_any_base_date_there_are_no_windows() {
        assert!(derive(&WindowFacts::default(), &[], d("2026-04-10")).is_empty());
    }
}
