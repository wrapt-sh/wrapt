//! `Graph::filter_visible` (plan KR10b D10): which of a set of entity ids a viewer may read.

use std::collections::HashSet;

use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Visible;
use wrapt_core::principal::Principal;
use wrapt_db::Tx;

use crate::sql::push_visible;
use crate::{Graph, GraphError};

impl Graph {
    /// The ids among `ids` that `principal` may read now: live (`active` or `archived`; deleted,
    /// merged, purged and erased rows are excluded) and passing `wrapt_authz`'s Content
    /// visibility predicate with the entity's own module. An id the graph does not know is
    /// simply absent from the result, as is every id the viewer may not read; the two cannot be
    /// told apart.
    ///
    /// One statement however many ids are given. It runs in any module's transaction (or the
    /// graph's), like [`Graph::resolve`]; the replay guard of the HTTP idempotency layer uses it
    /// (ADR-0004 "Replays never outlive access").
    ///
    /// # Errors
    /// [`GraphError`] when the database fails.
    #[tracing::instrument(skip_all, fields(ids = ids.len()))]
    pub async fn filter_visible(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        ids: &[Uuid],
    ) -> Result<HashSet<Uuid>, GraphError> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT e.id FROM graph.entity e WHERE e.state IN ('active', 'archived') AND e.id = ANY(",
        );
        qb.push_bind(ids.to_vec());
        qb.push(") AND ");
        push_visible(&mut qb, principal, "e", Visible::Content)?;
        let rows = qb.build().fetch_all(&mut **tx).await?;
        rows.iter()
            .map(|row| row.try_get::<Uuid, _>("id").map_err(GraphError::from))
            .collect()
    }
}
