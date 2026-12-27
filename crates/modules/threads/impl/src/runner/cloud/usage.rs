//! What a temporary (burst) cloud server shows: busy or idle, and an estimate of what it has cost
//! (OV5c). Information for the admin and nothing more: nothing here starts,
//! stops or destroys a server (O1 a). Counts and times only, never a thread's key, title or owner.

use std::collections::HashMap;

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{CostState, ServerState, ServerUsage};

use super::repo::ServerRow;
use crate::service::Failure;

/// A sandbox in one of these states holds no machine and no live work: a cold-suspended thread
/// keeps its disk only, the others are over.
const NOT_BUSY: &str = "('suspended_cold', 'terminated', 'failed')";

/// What the cost of a server is made from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CostInputs {
    pub(crate) price_hourly: Option<f64>,
    /// Whether anything was created at the provider.
    pub(crate) has_provider_ref: bool,
    pub(crate) state: ServerState,
    pub(crate) created_at: Timestamp,
    pub(crate) billing_ended_at: Option<Timestamp>,
    pub(crate) destroyed_at: Option<Timestamp>,
    pub(crate) last_checked_at: Option<Timestamp>,
    /// The clock the figure is read at.
    pub(crate) as_of: Timestamp,
}

#[allow(clippy::cast_precision_loss)]
fn hours(from: Timestamp, to: Timestamp) -> f64 {
    let millis = to.as_jiff().as_millisecond() - from.as_jiff().as_millisecond();
    (millis.max(0) as f64) / 3_600_000.0
}

/// The estimated cost in US dollars and what it means, or `None` when it is not known: no price
/// (AWS holds no keys), or nothing was ever created at the provider.
///
/// The end of the bill is, in this order: `billing_ended_at` (final); for a `destroyed` row that
/// predates the column, `destroyed_at` (final); for a `gone` one that predates it, the last time
/// it was seen (final); for a `released` row, the release time `destroyed_at` (at least: the
/// admin deletes it themselves and Wrapt cannot confirm it); otherwise `as_of` (growing).
#[must_use]
pub(crate) fn cost_so_far(i: &CostInputs) -> Option<(f64, CostState)> {
    let price = i.price_hourly?;
    if !i.has_provider_ref {
        return None;
    }
    let (end, state) = if let Some(end) = i.billing_ended_at {
        (end, CostState::Final)
    } else {
        match i.state {
            ServerState::Destroyed => (i.destroyed_at.unwrap_or(i.as_of), CostState::Final),
            ServerState::Gone => (i.last_checked_at.unwrap_or(i.created_at), CostState::Final),
            ServerState::Released => (i.destroyed_at.unwrap_or(i.as_of), CostState::AtLeast),
            _ => (i.as_of, CostState::Growing),
        }
    };
    Some((price * hours(i.created_at, end), state))
}

/// What the database says about one server's profiles.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Load {
    /// How many profiles the server serves.
    pub(crate) members: i64,
    /// When the newest member joined.
    pub(crate) joined: Option<Timestamp>,
    /// Sandboxes holding work on those profiles.
    pub(crate) busy: i64,
}

/// The load of every given server, in one query.
pub(crate) async fn loads(tx: &mut Tx, servers: &[Uuid]) -> Result<HashMap<Uuid, Load>, Failure> {
    let q = format!(
        "SELECT s.id,
                (SELECT count(*) FROM threads.cloud_server_member m WHERE m.server_id = s.id),
                (SELECT max(m.added_at) FROM threads.cloud_server_member m WHERE m.server_id = s.id),
                (SELECT count(*) FROM threads.cloud_server_member m
                   JOIN threads.sandbox sb ON sb.runner = m.profile
                  WHERE m.server_id = s.id AND sb.state NOT IN {NOT_BUSY})
         FROM threads.cloud_server s WHERE s.id = ANY($1)"
    );
    let rows: Vec<(Uuid, i64, Option<Timestamp>, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(q))
        .bind(servers)
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, members, joined, busy)| {
            (
                id,
                Load {
                    members,
                    joined,
                    busy,
                },
            )
        })
        .collect())
}

fn later(a: Timestamp, b: Option<Timestamp>) -> Timestamp {
    match b {
        Some(b) if b.as_jiff() > a.as_jiff() => b,
        _ => a,
    }
}

/// The usage of a burst row read at `as_of`. `None` for a permanent server.
#[must_use]
pub(crate) fn assemble(row: &ServerRow, load: Load, as_of: Timestamp) -> Option<ServerUsage> {
    if !row.burst {
        return None;
    }
    let state = row.state()?;
    // Busy and idle exist while the server runs and serves at least one profile.
    let counted = state == ServerState::Running && load.members > 0;
    let busy_threads = counted.then(|| u32::try_from(load.busy).unwrap_or(u32::MAX));
    let idle_since = if counted && load.busy == 0 {
        load.joined.map(|joined| later(joined, row.last_busy_at))
    } else {
        None
    };
    let cost = cost_so_far(&CostInputs {
        price_hourly: row.price_hourly,
        has_provider_ref: row.provider_ref.is_some(),
        state,
        created_at: row.created_at,
        billing_ended_at: row.billing_ended_at,
        destroyed_at: row.destroyed_at,
        last_checked_at: row.last_checked_at,
        as_of,
    });
    Some(ServerUsage {
        as_of,
        busy_threads,
        idle_since,
        cost_so_far: cost.map(|(c, _)| c),
        cost_state: cost.map(|(_, s)| s),
        price_hourly: row.price_hourly,
    })
}

/// The usage of every burst row in `rows`, by server id: one query for all of them.
pub(crate) async fn for_rows(
    tx: &mut Tx,
    rows: &[ServerRow],
    as_of: Timestamp,
) -> Result<HashMap<Uuid, ServerUsage>, Failure> {
    let burst: Vec<Uuid> = rows.iter().filter(|r| r.burst).map(|r| r.id).collect();
    if burst.is_empty() {
        return Ok(HashMap::new());
    }
    let loads = loads(tx, &burst).await?;
    Ok(rows
        .iter()
        .filter(|r| r.burst)
        .filter_map(|r| {
            let load = loads.get(&r.id).copied().unwrap_or_default();
            Some((r.id, assemble(r, load, as_of)?))
        })
        .collect())
}

/// The reconcile job's sample: a `running` burst server with work on its profiles was busy now.
/// Read-only toward the provider; it changes this one column and acts on nothing.
pub(crate) async fn sample_busy(tx: &mut Tx, id: Uuid, now: Timestamp) -> Result<(), Failure> {
    let q = format!(
        "UPDATE threads.cloud_server s SET last_busy_at = $2
         WHERE s.id = $1 AND s.burst AND s.state = 'running'
           AND EXISTS (SELECT 1 FROM threads.cloud_server_member m
                         JOIN threads.sandbox sb ON sb.runner = m.profile
                        WHERE m.server_id = s.id AND sb.state NOT IN {NOT_BUSY})"
    );
    sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(id)
        .bind(now)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_jiff(jiff::Timestamp::from_second(1_800_000_000 + secs).unwrap())
    }

    const H: i64 = 3600;

    fn inputs() -> CostInputs {
        CostInputs {
            price_hourly: Some(0.1),
            has_provider_ref: true,
            state: ServerState::Running,
            created_at: at(0),
            billing_ended_at: None,
            destroyed_at: None,
            last_checked_at: None,
            as_of: at(3 * H),
        }
    }

    fn cost(i: CostInputs) -> Option<(f64, CostState)> {
        cost_so_far(&i)
    }

    fn is(got: Option<(f64, CostState)>, amount: f64, state: CostState) {
        let (c, s) = got.expect("a cost");
        assert!((c - amount).abs() < 1e-9, "{c} is not {amount}");
        assert_eq!(s, state);
    }

    #[test]
    fn a_running_server_costs_the_price_times_the_hours_and_is_growing() {
        is(cost(inputs()), 0.3, CostState::Growing);
    }

    #[test]
    fn a_destroyed_server_stops_at_destroyed_at() {
        let i = CostInputs {
            state: ServerState::Destroyed,
            destroyed_at: Some(at(2 * H)),
            as_of: at(50 * H),
            ..inputs()
        };
        is(cost(i), 0.2, CostState::Final);
    }

    #[test]
    fn billing_ended_at_wins_over_destroyed_at_and_the_clock() {
        let i = CostInputs {
            state: ServerState::Destroyed,
            billing_ended_at: Some(at(H)),
            destroyed_at: Some(at(2 * H)),
            as_of: at(50 * H),
            ..inputs()
        };
        is(cost(i), 0.1, CostState::Final);
    }

    #[test]
    fn a_gone_server_stops_at_the_last_sighting_or_its_creation() {
        let seen = CostInputs {
            state: ServerState::Gone,
            last_checked_at: Some(at(2 * H)),
            ..inputs()
        };
        is(cost(seen), 0.2, CostState::Final);
        let never = CostInputs {
            state: ServerState::Gone,
            ..inputs()
        };
        is(cost(never), 0.0, CostState::Final);
    }

    #[test]
    fn a_released_server_is_at_least_the_figure_at_the_release() {
        let i = CostInputs {
            state: ServerState::Released,
            destroyed_at: Some(at(H)),
            as_of: at(40 * H),
            ..inputs()
        };
        is(cost(i), 0.1, CostState::AtLeast);
    }

    #[test]
    fn a_released_server_that_was_gone_first_is_final_at_that_end() {
        let i = CostInputs {
            state: ServerState::Released,
            billing_ended_at: Some(at(H)),
            destroyed_at: Some(at(9 * H)),
            ..inputs()
        };
        is(cost(i), 0.1, CostState::Final);
    }

    #[test]
    fn no_price_or_no_provider_reference_means_no_cost() {
        let aws = CostInputs {
            price_hourly: None,
            ..inputs()
        };
        assert!(cost(aws).is_none());
        for state in [
            ServerState::Requested,
            ServerState::Failed,
            ServerState::Released,
            ServerState::Destroyed,
        ] {
            let i = CostInputs {
                has_provider_ref: false,
                state,
                destroyed_at: Some(at(H)),
                ..inputs()
            };
            assert!(cost(i).is_none(), "{state:?}");
        }
    }

    #[test]
    fn a_clock_before_creation_gives_zero() {
        let i = CostInputs {
            as_of: at(-H),
            ..inputs()
        };
        is(cost(i), 0.0, CostState::Growing);
    }
}
