//! Graceful shutdown (ADR-0129 decision 5, "Running"): the instance marks its running turns
//! `failed` with `interrupted`, bumps their asks' generation so the dying tasks store nothing more,
//! revokes the turns' grants and stops the tasks.

use uuid::Uuid;
use wrapt_core::id::GrantId;
use wrapt_db::Tx;

use super::{AskDeps, AskError, AskRuntime, grant, notice};

pub(super) async fn run(runtime: &AskRuntime, deps: &AskDeps) -> Result<u64, AskError> {
    let system = grant::system(deps, None);
    let now = system.now();
    let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, &system).await?;
    let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "WITH mine AS (\
             UPDATE shell.ask SET state = 'failed', generation = generation + 1, updated_at = $2 \
             WHERE instance_id = $1 AND state = 'running' RETURNING id, user_id) \
         UPDATE shell.ask_turn t SET state = 'failed', error_code = 'interrupted', \
             finished_at = $2 \
         FROM mine WHERE t.ask_id = mine.id AND t.state = 'running' \
         RETURNING mine.user_id, t.grant_id",
    )
    .bind(runtime.instance_id())
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    runtime.cancel_all();
    for (user, grant_id) in &rows {
        if let Some(g) = grant_id {
            grant::revoke(deps, GrantId::from_uuid(*g), "ask interrupted by shutdown").await;
        }
        notice::ask_updated(deps, wrapt_core::id::UserId::from_uuid(*user));
    }
    Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
}
