//! Plan text of a captured statement (a test-local copy of the idea in the performance plan's
//! explain helper): the statement runs as a generic prepared plan with `NULL` parameters, so
//! only its shape is judged, never a cost or a time.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgConnection, Row};

/// The number of `$n` parameters of `sql`.
fn parameter_count(sql: &str) -> usize {
    let mut max = 0;
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' {
            let mut j = i + 1;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 {
                max = max.max(sql[i + 1..j].parse::<usize>().unwrap());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    max
}

/// `EXPLAIN (COSTS off, VERBOSE)` of `sql` with every parameter `NULL`, lines joined by `\n`.
pub async fn explain_generic(conn: &mut PgConnection, sql: &str) -> String {
    let n = parameter_count(sql);
    sqlx::raw_sql("DEALLOCATE ALL")
        .execute(&mut *conn)
        .await
        .ok();
    sqlx::raw_sql("SET plan_cache_mode = force_generic_plan")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::raw_sql(AssertSqlSafe(format!("PREPARE pf_probe AS {sql}")))
        .execute(&mut *conn)
        .await
        .expect("PREPARE failed");
    let args = if n == 0 {
        String::new()
    } else {
        format!("({})", vec!["NULL"; n].join(", "))
    };
    let rows = sqlx::raw_sql(AssertSqlSafe(format!(
        "EXPLAIN (COSTS off, VERBOSE) EXECUTE pf_probe{args}"
    )))
    .fetch_all(&mut *conn)
    .await
    .expect("EXPLAIN failed");
    sqlx::raw_sql("DEALLOCATE pf_probe")
        .execute(&mut *conn)
        .await
        .unwrap();
    rows.iter()
        .map(|r| r.get::<String, _>(0))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `Output:` lines of every `Sort` node of `plan` that has no `Limit` below it: a sort of
/// the rows of a whole tab, not of a page (a sort above a `Limit`, or above a scan of the page
/// CTE `pw`, sorts the page only).
pub fn unbounded_sort_outputs(plan: &str) -> Vec<String> {
    let lines: Vec<&str> = plan.lines().collect();
    let indent = |l: &str| l.len() - l.trim_start().len();
    let mut out = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim_start().trim_start_matches("->").trim_start();
        if !(t.starts_with("Sort") || t.starts_with("Incremental Sort")) {
            continue;
        }
        let Some(next) = lines.get(i + 1) else {
            continue;
        };
        if !next.trim_start().starts_with("Output:") {
            continue;
        }
        let has_limit = lines[i + 1..]
            .iter()
            .take_while(|l| indent(l) > indent(line))
            .any(|l| {
                l.trim_start()
                    .trim_start_matches("->")
                    .trim_start()
                    .starts_with("Limit")
                    || l.contains("CTE Scan on pw")
            });
        if !has_limit {
            out.push((*next).to_owned());
        }
    }
    out
}
