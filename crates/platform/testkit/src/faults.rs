//! Forced database errors for tests: [`raise_once`] makes the next write to a table fail with a
//! chosen SQLSTATE exactly once, so a test can see how code reacts to a deadlock (`40P01`) or a
//! serialization failure (`40001`) and that its retry then succeeds.
//!
//! The helper installs, as the test database's owner, a `SECURITY DEFINER` trigger function and a
//! row trigger on the table. Firings are counted with a sequence: `nextval` is not rolled back
//! with the aborted transaction, so the retry sees a higher number and passes. Every call
//! installs its own objects, so a test may install several.

use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::{AssertSqlSafe, PgPool, raw_sql};

use crate::TestKitError;

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Makes the first row written to `table` (`schema.table`) after this call fail with `sqlstate`
/// (five characters, for example `40P01`); later writes pass.
///
/// # Errors
/// [`TestKitError::InvalidSetting`] for a table or SQLSTATE that is not plain, or a database
/// error from installing the trigger.
pub async fn raise_once(pool: &PgPool, table: &str, sqlstate: &str) -> Result<(), TestKitError> {
    raise_once_after(pool, table, sqlstate, 1).await
}

/// Like [`raise_once`], but the `n`-th row written (`n >= 1`) fails, so earlier writes of the
/// same transaction happen first.
///
/// # Errors
/// As for [`raise_once`]; also when `n` is 0.
pub async fn raise_once_after(
    pool: &PgPool,
    table: &str,
    sqlstate: &str,
    n: u32,
) -> Result<(), TestKitError> {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let valid_table = table
        .split_once('.')
        .is_some_and(|(s, t)| plain(s) && plain(t))
        && table.matches('.').count() == 1;
    let valid_state = sqlstate.len() == 5 && sqlstate.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid_table || !valid_state || n == 0 {
        return Err(TestKitError::InvalidSetting { name: "fault" });
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let name = format!("fault_{id}_{}", std::process::id());
    let (schema, rel) = table.split_once('.').unwrap_or_default();
    let sql = format!(
        r#"
CREATE SEQUENCE public."{name}";
CREATE FUNCTION public."{name}"() RETURNS trigger
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, public AS $f$
BEGIN
  IF nextval('public."{name}"') = {n} THEN
    RAISE EXCEPTION 'forced failure' USING ERRCODE = '{sqlstate}';
  END IF;
  IF TG_OP = 'DELETE' THEN RETURN OLD; END IF;
  RETURN NEW;
END
$f$;
CREATE TRIGGER "{name}" BEFORE INSERT OR UPDATE OR DELETE ON "{schema}"."{rel}"
FOR EACH ROW EXECUTE FUNCTION public."{name}"();
"#
    );
    raw_sql(AssertSqlSafe(sql))
        .execute(pool)
        .await
        .map_err(|source| TestKitError::Database {
            step: format!("installing a forced failure on {table}"),
            source,
        })?;
    Ok(())
}
