//! D17: the module's authoritative PC metadata for the graph consistency check.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use futures_core::Stream;
use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{HumanKey, Prefix};
use wrapt_core::time::SystemClock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_graph::{Acl, EntityKey, EntityMeta, EntityState, GraphError, RegistrySource};

const BATCH: i64 = 500;

/// The review module's registry source, streaming one row per retained proposal.
#[must_use]
pub fn review_registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(ReviewSource { db })
}

struct ReviewSource {
    db: Db,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    number: i64,
    state: String,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    updated_at: Timestamp,
}

impl Row {
    fn into_meta(self) -> Result<EntityMeta, GraphError> {
        let invalid = |what| GraphError::Invalid(format!("a proposal row has {what}"));
        let number = u64::try_from(self.number).map_err(|_| invalid("a bad number"))?;
        let key = HumanKey::new(Prefix::new("PC"), number).map_err(|_| invalid("a bad number"))?;
        let visibility =
            Visibility::parse(&self.visibility).ok_or_else(|| invalid("a bad visibility"))?;
        let data_class = self
            .data_class
            .as_deref()
            .map(str::parse::<DataClass>)
            .transpose()
            .map_err(|_| invalid("a bad data class"))?;
        Ok(EntityMeta {
            id: self.id,
            key: EntityKey::Key(key),
            title: "Proposed change".into(),
            chip_state: Some(self.state),
            acl: Acl {
                visibility,
                principals: self.acl_principals,
                data_class,
            },
            state: EntityState::Active,
            updated_at: self.updated_at,
        })
    }
}

async fn page(db: Db, after: i64, since: Option<Timestamp>) -> Result<Vec<Row>, GraphError> {
    let cx = Ctx::system("review.registry_source", Arc::new(SystemClock));
    let mut tx = Tx::begin(&db, crate::SCHEMA, &cx).await?;
    let rows = sqlx::query_as(
        "SELECT id, number, state, visibility, acl_principals, data_class, updated_at \
         FROM shell.proposal WHERE number > $1 \
         AND ($2::timestamptz IS NULL OR updated_at >= $2) ORDER BY number LIMIT $3",
    )
    .bind(after)
    .bind(since)
    .bind(BATCH)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// One page in memory and at most one pending read; each page releases its transaction before
/// yielding metadata. The source reads only metadata, never proposal content.
struct Rows {
    db: Db,
    since: Option<Timestamp>,
    after: i64,
    buffered: std::vec::IntoIter<Row>,
    pending: Option<BoxFuture<'static, Result<Vec<Row>, GraphError>>>,
    done: bool,
}

impl Stream for Rows {
    type Item = Result<EntityMeta, GraphError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(row) = this.buffered.next() {
                return Poll::Ready(Some(row.into_meta()));
            }
            if this.done {
                return Poll::Ready(None);
            }
            let pending = this
                .pending
                .get_or_insert_with(|| Box::pin(page(this.db.clone(), this.after, this.since)));
            let result = ready!(pending.as_mut().poll(cx));
            this.pending = None;
            match result {
                Ok(rows) => {
                    this.done = i64::try_from(rows.len()).is_ok_and(|n| n < BATCH);
                    if let Some(last) = rows.last() {
                        this.after = last.number;
                    }
                    this.buffered = rows.into_iter();
                }
                Err(error) => {
                    this.done = true;
                    return Poll::Ready(Some(Err(error)));
                }
            }
        }
    }
}

impl RegistrySource for ReviewSource {
    fn module(&self) -> &str {
        "review"
    }

    fn registry_rows(
        &self,
        since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        Box::pin(Rows {
            db: self.db.clone(),
            since,
            after: 0,
            buffered: Vec::new().into_iter(),
            pending: None,
            done: false,
        })
    }
}
