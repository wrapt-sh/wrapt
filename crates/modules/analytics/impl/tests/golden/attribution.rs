//! The attribution fixture (plan DT6 C1): two properties in one namespace (`att`), 141 days of
//! events from 2026-06-01, and one step change at `T0` (a Wednesday) on property `alpha` only.
//!
//! Per day and property: 10 `signup` events and a number of `purchase` events,
//! `base + [day index % 4 == 0]`; any 28 consecutive days hold exactly seven of the extra ones,
//! so the 28-day means are exact: alpha buys 3.25 a day before `T0` and 5.25 after, beta 3.25
//! throughout. Alpha's events come from `DE`; beta's from `FR` before `T0` and `US` after, so an
//! analysis that reads beta sees a traffic-mix change and one that reads only alpha does not.
//! Fictional data only.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use crate::fixture::{BASE_MS, DAY_MS, Env, Ev};

pub const NS: &str = "att";
pub const ALPHA: (u16, &str) = (6, "alpha");
pub const BETA: (u16, &str) = (7, "beta");
/// 2026-06-01T00:00:00Z, a Monday.
pub const FIRST_MS: i64 = BASE_MS - 63 * DAY_MS;
/// The days of data: 2026-06-01 to 2026-10-19.
pub const DAYS: i64 = 141;
/// 2026-08-12T12:00:00Z, a Wednesday: the change.
pub const T0: &str = "2026-08-12T12:00:00Z";
/// The first day after the change day (2026-08-13).
const AFTER_MS: i64 = BASE_MS + 10 * DAY_MS;

/// The events of both properties.
pub fn events() -> Vec<Ev> {
    let mut out = Vec::new();
    let mut n: u128 = 0;
    for (id, slug) in [ALPHA, BETA] {
        for day in 0..DAYS {
            let day_ms = FIRST_MS + day * DAY_MS;
            let after = day_ms >= AFTER_MS;
            let extra = i64::from(day % 4 == 0);
            let purchases = match (slug, after) {
                ("alpha", true) => 5,
                _ => 3,
            } + extra;
            let country = match (slug, after) {
                ("alpha", _) => "DE",
                (_, false) => "FR",
                (_, true) => "US",
            };
            let mut push = |event: &str, k: i64| {
                n += 1;
                let mut ev = Env::bare_event(n, NS, id, event, day_ms + k * 3_000_000);
                ev.anonymous_id = format!("v{id}-{}", k % 5);
                ev.visitor_hash = u64::from(id) * 1000 + u64::try_from(k % 5).unwrap() + 1;
                ev.country = country.to_owned();
                out.push(ev);
            };
            for k in 0..10 {
                push("signup", k);
            }
            for k in 0..purchases {
                push("purchase", k);
            }
        }
    }
    out
}
