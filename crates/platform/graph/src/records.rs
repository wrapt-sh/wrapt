//! What a caller may see of records, for code that has no right to read the table: a plugin that is
//! a program of its own gets titles only this way.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::refs::Ref;
use wrapt_core::remote::Lost;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::{Db, Tx};

use crate::{Graph, GraphError, Resolution, SCHEMA};

/// The most references of one question.
pub const MOST_REFS: usize = 500;

/// Why records cannot be looked up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordsError {
    /// More than [`MOST_REFS`] references.
    #[error("at most {MOST_REFS} references at once")]
    TooMany,
    /// The caller may not ask.
    #[error("{0}")]
    Forbidden(String),
    /// Not now.
    #[error("records cannot be looked up now")]
    Unavailable,
}

impl From<Lost> for RecordsError {
    fn from(lost: Lost) -> Self {
        match lost {
            Lost::Refused {
                code: ErrorCode::Forbidden,
                message,
            } => Self::Forbidden(message),
            _ => Self::Unavailable,
        }
    }
}

/// Looks records up by their references.
#[wrapt_core::contract(remote = "records")]
#[async_trait]
pub trait Records: Send + Sync {
    /// What `cx` may see of each of `refs`, in their order. One that nobody has and one that the
    /// caller may not know of are the same answer,
    /// [`Unavailable`](crate::ResolveState::Unavailable). One that they may know of and not read,
    /// because they lack its data class, is [`Restricted`](crate::ResolveState::Restricted) and
    /// has no title.
    ///
    /// # Errors
    /// More than [`MOST_REFS`] references, or the database's.
    async fn resolve(&self, cx: &Ctx, refs: &[Ref]) -> Result<Vec<Resolution>, RecordsError>;
}

/// The modules whose plugins are off now.
pub type HiddenModules = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

struct Reader {
    db: Db,
    graph: Graph,
    hidden: HiddenModules,
}

/// The records of `graph`. Those of the modules in `hidden` are seen by nobody.
#[must_use]
pub fn records(db: Db, graph: Graph, hidden: HiddenModules) -> Arc<dyn Records> {
    Arc::new(Reader { db, graph, hidden })
}

#[async_trait]
impl Records for Reader {
    async fn resolve(&self, cx: &Ctx, refs: &[Ref]) -> Result<Vec<Resolution>, RecordsError> {
        if refs.len() > MOST_REFS {
            return Err(RecordsError::TooMany);
        }
        let read = async {
            let mut tx = Tx::begin(&self.db, SCHEMA, cx).await?;
            let found = self.graph.resolve(&mut tx, cx.principal(), refs).await?;
            tx.rollback().await?;
            Ok::<_, GraphError>(found)
        };
        let found = read.await.map_err(|error| {
            tracing::error!(%error, "records cannot be looked up");
            RecordsError::Unavailable
        })?;
        let hidden = (self.hidden)();
        Ok(found.into_iter().map(|r| r.without(&hidden)).collect())
    }
}
