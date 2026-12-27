//! DDL for the range partitions of the outbox (weekly) and the audit tables (monthly). The
//! partition maintenance job (KR6) runs it as `harness_migrator`; tests run it the same way.
//!
//! Bounds are explicit UTC timestamps, so the DDL does not depend on the session time zone. The
//! job must only create ranges strictly after the newest row of the default partition: PostgreSQL
//! refuses to attach a range that already has rows in the default.

use jiff::{Span, civil::Weekday};
use wrapt_core::time::Date;

/// One `CREATE TABLE ... PARTITION OF` statement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionDdl {
    /// The qualified partition name, e.g. `events.outbox_p20261102`.
    pub name: String,
    /// The statement.
    pub sql: String,
}

/// A date that is not the start of a partition range.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PartitionError {
    /// A weekly outbox partition must start on a Monday.
    #[error("{0} is not a Monday")]
    NotMonday(Date),
    /// A monthly audit partition must start on the first day of a month.
    #[error("{0} is not the first day of a month")]
    NotFirstOfMonth(Date),
    /// The range end is past year 9999.
    #[error("{0} is too late for a partition range")]
    OutOfRange(Date),
}

/// The storage options of a new partition (retention plan D7, profile P4). A partitioned parent
/// cannot carry them, so every partition is created with them. `fillfactor` is 80 for the outbox
/// (the publisher updates each row once) and 90 for the insert-only audit tables.
pub(crate) fn storage_options(fillfactor: u8) -> String {
    format!(
        "fillfactor = {fillfactor}, autovacuum_vacuum_scale_factor = 0.02, \
         autovacuum_vacuum_insert_scale_factor = 0.05, autovacuum_analyze_scale_factor = 0.05"
    )
}

fn partition(parent: &str, suffix: &str, from: Date, to: Date, fillfactor: u8) -> PartitionDdl {
    let name = format!("{parent}_p{suffix}");
    let options = storage_options(fillfactor);
    let sql = format!(
        "CREATE TABLE {name} PARTITION OF {parent} \
         FOR VALUES FROM ('{from} 00:00:00+00') TO ('{to} 00:00:00+00') WITH ({options})"
    );
    PartitionDdl { name, sql }
}

fn plus(d: Date, span: Span) -> Result<Date, PartitionError> {
    d.as_jiff()
        .checked_add(span)
        .ok()
        .and_then(|d| Date::from_jiff(d).ok())
        .ok_or(PartitionError::OutOfRange(d))
}

/// The partition of `events.outbox` for the week `[week_start, week_start + 7 days)`, named
/// `events.outbox_pYYYYMMDD`.
///
/// # Errors
/// [`PartitionError::NotMonday`] when `week_start` is not a Monday.
pub fn weekly_outbox(week_start: Date) -> Result<PartitionDdl, PartitionError> {
    let d = week_start.as_jiff();
    if d.weekday() != Weekday::Monday {
        return Err(PartitionError::NotMonday(week_start));
    }
    let next = plus(week_start, Span::new().days(7))?;
    let suffix = format!("{:04}{:02}{:02}", d.year(), d.month(), d.day());
    Ok(partition("events.outbox", &suffix, week_start, next, 80))
}

/// The partitions of `audit.entry` and `audit.agent_call` for the month starting `month_start`,
/// named `audit.entry_pYYYYMM` and `audit.agent_call_pYYYYMM`.
///
/// # Errors
/// [`PartitionError::NotFirstOfMonth`] when `month_start` is not the first day of a month.
pub fn monthly_audit(month_start: Date) -> Result<Vec<PartitionDdl>, PartitionError> {
    let d = month_start.as_jiff();
    if d.day() != 1 {
        return Err(PartitionError::NotFirstOfMonth(month_start));
    }
    let next = plus(month_start, Span::new().months(1))?;
    let suffix = format!("{:04}{:02}", d.year(), d.month());
    Ok(["audit.entry", "audit.agent_call"]
        .into_iter()
        .map(|parent| partition(parent, &suffix, month_start, next, 90))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> Date {
        s.parse().unwrap()
    }

    #[test]
    fn weekly_outbox_names_and_bounds() {
        let ddl = weekly_outbox(date("2026-11-02")).unwrap();
        assert_eq!(ddl.name, "events.outbox_p20261102");
        assert_eq!(
            ddl.sql,
            "CREATE TABLE events.outbox_p20261102 PARTITION OF events.outbox \
             FOR VALUES FROM ('2026-11-02 00:00:00+00') TO ('2026-11-09 00:00:00+00') \
             WITH (fillfactor = 80, autovacuum_vacuum_scale_factor = 0.02, \
             autovacuum_vacuum_insert_scale_factor = 0.05, autovacuum_analyze_scale_factor = 0.05)"
        );
    }

    #[test]
    fn weekly_outbox_crosses_month_and_year_ends() {
        let ddl = weekly_outbox(date("2026-12-28")).unwrap();
        assert!(
            ddl.sql.contains("TO ('2027-01-04 00:00:00+00')"),
            "{}",
            ddl.sql
        );
    }

    #[test]
    fn weekly_outbox_rejects_other_days() {
        for d in ["2026-11-01", "2026-11-03", "2026-11-08"] {
            assert_eq!(
                weekly_outbox(date(d)),
                Err(PartitionError::NotMonday(date(d)))
            );
        }
    }

    #[test]
    fn monthly_audit_names_and_bounds() {
        let ddl = monthly_audit(date("2026-12-01")).unwrap();
        let names: Vec<_> = ddl.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["audit.entry_p202612", "audit.agent_call_p202612"]);
        assert_eq!(
            ddl[0].sql,
            "CREATE TABLE audit.entry_p202612 PARTITION OF audit.entry \
             FOR VALUES FROM ('2026-12-01 00:00:00+00') TO ('2027-01-01 00:00:00+00') \
             WITH (fillfactor = 90, autovacuum_vacuum_scale_factor = 0.02, \
             autovacuum_vacuum_insert_scale_factor = 0.05, autovacuum_analyze_scale_factor = 0.05)"
        );
        assert!(
            ddl[1].sql.starts_with(
                "CREATE TABLE audit.agent_call_p202612 PARTITION OF audit.agent_call "
            )
        );
    }

    #[test]
    fn monthly_audit_rejects_other_days() {
        for d in ["2026-12-02", "2026-12-31"] {
            assert_eq!(
                monthly_audit(date(d)),
                Err(PartitionError::NotFirstOfMonth(date(d)))
            );
        }
    }
}
