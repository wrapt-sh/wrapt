//! [`Tx`]: a transaction that runs as the owning crate's role (ADR-0002, ADR-0003, plan D15).

use std::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Poll;
use std::time::Duration;

use sqlx::{AssertSqlSafe, PgConnection, PgPool, Postgres, SqlSafeStr, Transaction, raw_sql};
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::CorrelationId;

use crate::{Db, DbError, Delegation, Schema};

/// Per-transaction overrides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxOptions {
    /// Replaces the [`Db`]'s default statement timeout for this transaction.
    pub statement_timeout: Option<Duration>,
}

/// A database transaction that runs as `harness_<schema>`.
///
/// [`Tx::begin`] checks out a connection and sends `BEGIN; SET LOCAL ROLE "harness_<schema>";
/// SET LOCAL statement_timeout = '<n>ms'` as one simple-query batch, so the connection has
/// no privileges but the schema role's for the whole transaction, and both settings end with it.
/// The `Tx` remembers the schema, the actor and the correlation id for the helpers that need them
/// (`occ::finish_update`, the audit trail).
///
/// It dereferences to [`PgConnection`], so `&mut *tx` is an sqlx executor. Dropping it without
/// [`commit`](Tx::commit) rolls the transaction back.
///
/// # Delegated scope and poisoning
/// [`Tx::delegated`] runs a closure as a foundation plugin's role inside this transaction and
/// always switches back. When it cannot be sure the role is the caller's again (switching back
/// failed, or the scope's future was dropped before it finished), the `Tx` is **poisoned**: it
/// must never run another statement, because it might do so as the foundation. Then
/// `Deref`/`DerefMut` **panic** with a clear message (using it is a programming error),
/// [`commit`](Tx::commit) rolls the transaction back and returns an error, and dropping it rolls
/// back. A scope whose switch into the role failed leaves the transaction aborted by the server:
/// its `commit` also returns an error instead of the server's silent rollback.
pub struct Tx {
    inner: Transaction<'static, Postgres>,
    schema: Schema,
    actor: Option<Actor>,
    correlation_id: Option<CorrelationId>,
    db: Db,
    after_commit: Vec<AfterCommit>,
    /// Inside a delegated scope: no nesting.
    in_scope: bool,
    /// The transaction may be running as the wrong role: no statement may run (see the type's docs).
    /// Shared with the scope's drop guard, which sets it when the scope is cancelled.
    poisoned: Arc<AtomicBool>,
    /// A delegated scope's role switch failed and aborted the transaction: it cannot commit.
    failed: bool,
}

/// A hook registered with [`Tx::after_commit`].
type AfterCommit = Box<dyn FnOnce(&Db) + Send + Sync>;

impl std::fmt::Debug for Tx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tx")
            .field("schema", &self.schema)
            .field("actor", &self.actor)
            .field("correlation_id", &self.correlation_id)
            .field("after_commit_hooks", &self.after_commit.len())
            .field("in_scope", &self.in_scope)
            .field("poisoned", &self.is_poisoned())
            .finish_non_exhaustive()
    }
}

impl Tx {
    /// Begins a transaction as the role of `schema` with the [`Db`]'s default statement timeout.
    ///
    /// # Errors
    /// [`DbError::Unavailable`] when no connection can be had; [`DbError::RoleSwitch`] when the
    /// role cannot be assumed (it does not exist, or the connected role may not switch to it).
    pub async fn begin(db: &Db, schema: Schema, cx: &Ctx) -> Result<Tx, DbError> {
        Self::begin_with(db, schema, cx, TxOptions::default()).await
    }

    /// [`Tx::begin`] with per-transaction [`TxOptions`].
    ///
    /// # Errors
    /// As for [`Tx::begin`].
    pub async fn begin_with(
        db: &Db,
        schema: Schema,
        cx: &Ctx,
        opts: TxOptions,
    ) -> Result<Tx, DbError> {
        let timeout = opts
            .statement_timeout
            .unwrap_or_else(|| db.statement_timeout());
        Self::start(
            db,
            db.for_schema(&schema),
            schema,
            Some(cx.actor().clone()),
            Some(cx.correlation_id()),
            timeout,
        )
        .await
    }

    /// A transaction with no actor, for work the platform does by itself (the startup version
    /// check, plan D6). A system `Ctx` arrives with the identity module.
    pub(crate) async fn begin_internal(db: &Db, schema: Schema) -> Result<Tx, DbError> {
        // The main pool, whatever the config: the check proves that `harness_app` can switch to
        // the schema's role, and a plugin pool may not be enabled yet.
        Self::start(db, db.pool(), schema, None, None, db.statement_timeout()).await
    }

    async fn start(
        db: &Db,
        pool: &PgPool,
        schema: Schema,
        actor: Option<Actor>,
        correlation_id: Option<CorrelationId>,
        statement_timeout: Duration,
    ) -> Result<Tx, DbError> {
        // The role is `wrapt_` plus a validated `[a-z][a-z0-9_]*` name, so quoting is enough.
        // A timeout of 0 would disable the limit, so the smallest value is 1 ms.
        let millis = u64::try_from(statement_timeout.as_millis())
            .unwrap_or(u64::MAX)
            .max(1);
        let batch = format!(
            "BEGIN; SET LOCAL ROLE \"{}\"; SET LOCAL statement_timeout = '{millis}ms'",
            db.role_for(&schema).role()
        );
        // A failed batch leaves the connection inside an aborted transaction; the pool's
        // `after_release` hook (plan D15, `Db::pool_options`) closes it instead of reusing it.
        let inner = pool
            .begin_with(AssertSqlSafe(batch).into_sql_str())
            .await
            .map_err(|error| role_switch_error(schema.name(), DbError::from_sqlx(error)))?;
        Ok(Tx {
            inner,
            schema,
            actor,
            correlation_id,
            db: db.clone(),
            after_commit: Vec::new(),
            in_scope: false,
            poisoned: Arc::new(AtomicBool::new(false)),
            failed: false,
        })
    }

    /// Registers `hook` to run once, after this transaction commits successfully. It is dropped
    /// unrun on [`rollback`](Tx::rollback), on a failed commit, and when the `Tx` is dropped.
    /// The hook receives the transaction's [`Db`] and must not block: spawn a task for work that
    /// needs `await` (it runs inline in [`commit`](Tx::commit), after the commit returned).
    pub fn after_commit(&mut self, hook: impl FnOnce(&Db) + Send + Sync + 'static) {
        self.after_commit.push(Box::new(hook));
    }

    /// Commits the transaction. A poisoned transaction, and one aborted by a failed delegated
    /// scope, is rolled back instead and this returns [`DbError::Delegation`]; no `after_commit`
    /// hook runs.
    ///
    /// # Errors
    /// The database's error, classified as for any [`DbError`].
    pub async fn commit(self) -> Result<(), DbError> {
        let refuse = self.is_poisoned() || self.failed;
        let Tx {
            inner,
            db,
            after_commit,
            ..
        } = self;
        if refuse {
            // The server would turn COMMIT of an aborted transaction into a silent ROLLBACK, and a
            // poisoned one may hold work done as the wrong role: roll back and say so.
            let _ = inner.rollback().await;
            return Err(DbError::Delegation {
                reason: "the transaction is poisoned or aborted by a delegated scope and was rolled back",
            });
        }
        inner.commit().await.map_err(DbError::from_sqlx)?;
        for hook in after_commit {
            hook(&db);
        }
        Ok(())
    }

    /// Rolls the transaction back.
    ///
    /// # Errors
    /// The database's error, classified as for any [`DbError`].
    pub async fn rollback(self) -> Result<(), DbError> {
        self.inner.rollback().await.map_err(DbError::from_sqlx)
    }

    /// Runs `f` as the foundation's role inside this transaction (ADR-0126, section 2).
    ///
    /// Within the same database transaction it executes `SET LOCAL ROLE "<foundation role>"`,
    /// makes [`schema`](Tx::schema) report the foundation's schema while `f` runs, and then
    /// switches back to the caller's role and schema, whether `f` returned `Ok`, `Err` or
    /// panicked (the original panic is resumed after the switch back). The actor and the
    /// correlation id stay the caller's. Nothing else changes: the transaction, its snapshot and
    /// its statement timeout are the caller's, so the foundation's writes commit or roll back with
    /// the caller's.
    ///
    /// Only the composition root can make a [`Delegation`], and the database independently lets
    /// the switch succeed only for a login role that the bootstrap made a member of the
    /// foundation's role.
    ///
    /// # Errors
    /// * [`DbError::Delegation`] (nothing ran, the transaction is unchanged) when this
    ///   transaction is already inside a scope (they do not nest), its schema is not one of the
    ///   delegation's callers, or it is poisoned or already failed.
    /// * [`DbError::RoleSwitch`] when the switch into the foundation's role fails (the dependent's
    ///   login role is not a member of it); the server aborts the transaction, so it cannot
    ///   commit. `f` does not run.
    /// * `f`'s own error, after the switch back.
    /// * [`DbError::RoleSwitch`] naming the caller's schema when the switch back fails (for
    ///   example `f` swallowed a statement error and left the transaction aborted); the `Tx` is
    ///   then poisoned and `commit` rolls back. When `f` itself failed, its error is returned and
    ///   the `Tx` is poisoned all the same.
    ///
    /// # Cancellation
    /// If the returned future is dropped before it finishes, the `Tx` is poisoned (see the type's
    /// docs); nothing async runs in `Drop`.
    ///
    /// # Panics
    /// Resumes a panic of `f`.
    pub async fn delegated<T, E, F>(&mut self, delegation: &Delegation, f: F) -> Result<T, E>
    where
        E: From<DbError>,
        F: AsyncFnOnce(&mut Tx) -> Result<T, E>,
    {
        if self.in_scope {
            return Err(DbError::Delegation {
                reason: "the transaction is already inside a delegated scope",
            }
            .into());
        }
        if self.is_poisoned() || self.failed {
            return Err(DbError::Delegation {
                reason: "the transaction is poisoned or already failed",
            }
            .into());
        }
        if !delegation.callers().contains(&self.schema) {
            return Err(DbError::Delegation {
                reason: "the transaction's schema is not a caller of this delegation",
            }
            .into());
        }
        let caller = self.schema.clone();
        let foundation = delegation.foundation().clone();
        // Armed until the role is known to be the caller's again: dropping this future anywhere
        // in between (cancellation) poisons the transaction.
        let mut guard = PoisonOnDrop {
            flag: Arc::clone(&self.poisoned),
            armed: true,
        };

        if let Err(error) = self.set_local_role(&foundation).await {
            // A refused `SET ROLE` leaves the role as it was but aborts the transaction.
            self.failed = true;
            guard.armed = false;
            return Err(role_switch_error(foundation.name(), DbError::from_sqlx(error)).into());
        }
        self.schema = foundation;
        self.in_scope = true;

        let outcome = {
            let fut = f(&mut *self);
            let mut fut = pin!(fut);
            // Catch a panic of `f` at its poll, so the switch back runs before it propagates.
            std::future::poll_fn(|cx| {
                match catch_unwind(AssertUnwindSafe(|| fut.as_mut().poll(cx))) {
                    Ok(Poll::Pending) => Poll::Pending,
                    Ok(Poll::Ready(value)) => Poll::Ready(Ok(value)),
                    Err(panic) => Poll::Ready(Err(panic)),
                }
            })
            .await
        };

        match self.set_local_role(&caller).await {
            Ok(()) => {
                self.schema = caller;
                self.in_scope = false;
                guard.armed = false;
                match outcome {
                    Ok(result) => result,
                    Err(panic) => resume_unwind(panic),
                }
            }
            Err(error) => {
                // The role may still be the foundation's: stay poisoned (the guard fires).
                self.failed = true;
                tracing::error!(
                    schema = caller.name(),
                    "could not switch back from a delegated scope; the transaction is poisoned"
                );
                match outcome {
                    Ok(Err(f_error)) => Err(f_error),
                    Ok(Ok(_)) => Err(DbError::RoleSwitch {
                        schema: caller.name().to_owned(),
                        error,
                    }
                    .into()),
                    Err(panic) => resume_unwind(panic),
                }
            }
        }
    }

    async fn set_local_role(&mut self, schema: &Schema) -> Result<(), sqlx::Error> {
        // The role is `harness_` plus a validated `[a-z][a-z0-9_]*` name, so quoting is enough.
        let statement = format!("SET LOCAL ROLE \"{}\"", schema.role());
        raw_sql(AssertSqlSafe(statement))
            .execute(&mut *self.inner)
            .await
            .map(|_| ())
    }

    fn is_poisoned(&self) -> bool {
        self.poisoned.load(Ordering::Acquire)
    }

    fn assert_not_poisoned(&self) {
        assert!(
            !self.is_poisoned(),
            "this transaction is poisoned: a delegated scope was cancelled or could not switch back, \
             so it may be running as another role and must not run any statement; it can only be \
             committed (which rolls it back and fails) or dropped"
        );
    }

    /// The schema whose role this transaction runs as.
    #[must_use]
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Who is acting. `None` only for the platform's own startup-check transaction.
    #[must_use]
    pub fn actor(&self) -> Option<&Actor> {
        self.actor.as_ref()
    }

    /// The correlation id of the request. `None` only for the platform's own startup-check
    /// transaction.
    #[must_use]
    pub fn correlation_id(&self) -> Option<CorrelationId> {
        self.correlation_id
    }
}

/// Poisons the transaction when the delegated scope's future is dropped before it disarmed the
/// guard: no async work in `Drop`, only a flag.
struct PoisonOnDrop {
    flag: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for PoisonOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.flag.store(true, Ordering::Release);
        }
    }
}

/// Maps a failure of the begin batch: only "role does not exist" (22023) and "insufficient
/// privilege" (42501) mean the role switch failed; everything else (unavailable, timeouts, other
/// internal errors) passes through unchanged.
fn role_switch_error(schema: &str, error: DbError) -> DbError {
    match error {
        DbError::Internal {
            sqlstate: Some(code),
            error,
        } if code == "22023" => DbError::RoleSwitch {
            schema: schema.to_owned(),
            error,
        },
        DbError::PermissionDenied { error } => DbError::RoleSwitch {
            schema: schema.to_owned(),
            error,
        },
        other => other,
    }
}

impl Deref for Tx {
    type Target = PgConnection;

    fn deref(&self) -> &PgConnection {
        self.assert_not_poisoned();
        &self.inner
    }
}

impl DerefMut for Tx {
    fn deref_mut(&mut self) -> &mut PgConnection {
        self.assert_not_poisoned();
        &mut self.inner
    }
}

/// Begins a raw transaction on `pool` with `SET LOCAL statement_timeout`, as one simple-query
/// batch (`BEGIN; SET LOCAL statement_timeout = '<n>ms'`).
///
/// For callers that cannot use [`Tx`]: work as a role other than `harness_<schema>` (the DDL pool
/// acts as `harness_migrator`; call `SET LOCAL ROLE` after this), or a bare pool. A timeout of 0
/// would disable the limit, so the smallest value is 1 ms, as for [`Tx`]. Every raw transaction
/// outside `wrapt-db` goes through this (ADR-0003; the `no_raw_begin` lint test).
///
/// # Errors
/// The database's or the pool's error.
pub async fn begin_bounded(
    pool: &PgPool,
    statement_timeout: Duration,
) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
    let millis = u64::try_from(statement_timeout.as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let batch = format!("BEGIN; SET LOCAL statement_timeout = '{millis}ms'");
    pool.begin_with(AssertSqlSafe(batch).into_sql_str()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_role_errors_become_role_switch() {
        let internal = |code: &str| DbError::Internal {
            sqlstate: Some(code.to_owned()),
            error: sqlx::Error::RowNotFound,
        };
        assert!(matches!(
            role_switch_error("s", internal("22023")),
            DbError::RoleSwitch { .. }
        ));
        assert!(matches!(
            role_switch_error(
                "s",
                DbError::PermissionDenied {
                    error: sqlx::Error::RowNotFound
                }
            ),
            DbError::RoleSwitch { .. }
        ));
        assert!(matches!(
            role_switch_error("s", internal("XX000")),
            DbError::Internal { .. }
        ));
        assert!(matches!(
            role_switch_error(
                "s",
                DbError::Internal {
                    sqlstate: None,
                    error: sqlx::Error::RowNotFound
                }
            ),
            DbError::Internal { .. }
        ));
        assert!(matches!(
            role_switch_error("s", DbError::NotFound),
            DbError::NotFound
        ));
    }
}
