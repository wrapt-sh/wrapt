//! Query-plan assertions for plan tests (performance plan PF1).
//!
//! [`explain`] runs `EXPLAIN (COSTS off)` (never `ANALYZE`, so nothing executes) and returns the
//! plan text. The helpers read plan text only: they never look at a cost or a time. A test seeds
//! enough rows with `generate_series`, runs `ANALYZE`, and then asserts on node types and index
//! names with [`assert_plan_uses_index`] and [`assert_plan_lacks`].
//!
//! Bound parameters: Postgres accepts `$1` in `EXPLAIN` over the extended protocol, so
//! [`explain_with`] lets a closure bind them. The planner then plans a generic statement, which
//! can differ from a plan built for literal values. When a plan depends on the value (selective
//! filters), inline the literals into `sql` and use [`explain`].

use sqlx::postgres::{PgArguments, Postgres};
use sqlx::query::Query;
use sqlx::{AssertSqlSafe, PgConnection};

/// Plan text for `sql` with literals inlined, lines joined with `\n`.
///
/// # Panics
/// Panics when Postgres rejects the statement: a plan test with a broken query must fail.
#[allow(clippy::expect_used)]
pub async fn explain(conn: &mut PgConnection, sql: &str) -> String {
    explain_with(conn, sql, |q| q).await
}

/// Like [`explain`] for a statement with `$n` parameters: `bind` receives the `EXPLAIN` query and
/// returns it with the parameters bound.
///
/// # Panics
/// Panics when Postgres rejects the statement.
#[allow(clippy::expect_used)]
pub async fn explain_with<F>(conn: &mut PgConnection, sql: &str, bind: F) -> String
where
    F: for<'q> FnOnce(Query<'q, Postgres, PgArguments>) -> Query<'q, Postgres, PgArguments>,
{
    let text = format!("EXPLAIN (COSTS off) {sql}");
    let rows: Vec<(String,)> = bind(sqlx::query(AssertSqlSafe(text)))
        .try_map(|row: sqlx::postgres::PgRow| {
            sqlx::Row::try_get::<String, _>(&row, 0).map(|s| (s,))
        })
        .fetch_all(&mut *conn)
        .await
        .expect("EXPLAIN failed");
    rows.into_iter()
        .map(|(line,)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// True when a scan node of `plan` names `index` as a whole word (`Index Scan using <index>`,
/// `Index Only Scan using`, `Bitmap Index Scan on <index>`). A longer name that merely starts
/// with `index` does not match.
#[must_use]
pub fn plan_uses_index(plan: &str, index: &str) -> bool {
    if index.is_empty() {
        return false;
    }
    plan.lines().any(|line| {
        let t = line.trim_start().trim_start_matches("->").trim_start();
        let is_scan = t.starts_with("Index Scan using ")
            || t.starts_with("Index Only Scan using ")
            || t.starts_with("Bitmap Index Scan on ");
        is_scan
            && line.match_indices(index).any(|(i, _)| {
                let before_ok = i == 0 || !is_word_byte(line.as_bytes()[i - 1]);
                let after = i + index.len();
                let after_ok = after >= line.len() || !is_word_byte(line.as_bytes()[after]);
                before_ok && after_ok
            })
    })
}

/// True when `plan` does not contain `needle` (for example `"Seq Scan on label"`, `"SubPlan"`,
/// `"Sort"`).
#[must_use]
pub fn plan_lacks(plan: &str, needle: &str) -> bool {
    !plan.contains(needle)
}

/// Panics, printing the whole plan, unless [`plan_uses_index`].
///
/// # Panics
/// When the plan does not use the index.
#[track_caller]
pub fn assert_plan_uses_index(plan: &str, index: &str) {
    assert!(
        plan_uses_index(plan, index),
        "expected the plan to use index `{index}`, plan was:\n{plan}"
    );
}

/// Panics, printing the whole plan, unless [`plan_lacks`].
///
/// # Panics
/// When the plan contains `needle`.
#[track_caller]
pub fn assert_plan_lacks(plan: &str, needle: &str) {
    assert!(
        plan_lacks(plan, needle),
        "expected the plan not to contain `{needle}`, plan was:\n{plan}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAN: &str = "Limit\n  ->  Index Scan using task_due_idx on task\n        Index Cond: (due_date > '2026-01-01'::date)\n  ->  Bitmap Heap Scan on label\n        ->  Bitmap Index Scan on label_name_idx\n";

    #[test]
    fn index_names_match_as_whole_words() {
        assert!(plan_uses_index(PLAN, "task_due_idx"));
        assert!(plan_uses_index(PLAN, "label_name_idx"));
        assert!(!plan_uses_index(PLAN, "task_due"));
        assert!(!plan_uses_index(PLAN, "due_idx"));
        assert!(!plan_uses_index(PLAN, "task_updated_idx"));
        assert!(!plan_uses_index(PLAN, ""));
    }

    #[test]
    fn index_name_in_a_condition_is_not_a_scan() {
        let plan = "Seq Scan on task\n  Filter: (note = 'task_due_idx')";
        assert!(!plan_uses_index(plan, "task_due_idx"));
    }

    #[test]
    fn index_only_scan_counts() {
        assert!(plan_uses_index("Index Only Scan using a_idx on t", "a_idx"));
    }

    #[test]
    fn lacks_is_substring_absence() {
        assert!(plan_lacks(PLAN, "Seq Scan"));
        assert!(plan_lacks(PLAN, "SubPlan"));
        assert!(!plan_lacks(PLAN, "Bitmap Heap Scan"));
    }

    #[test]
    #[should_panic(expected = "plan was:")]
    fn assert_uses_index_prints_the_plan() {
        assert_plan_uses_index(PLAN, "nope_idx");
    }

    #[test]
    #[should_panic(expected = "Limit")]
    fn assert_lacks_prints_the_plan() {
        assert_plan_lacks(PLAN, "Index Scan");
    }
}
