//! The session-rules port (plan DT5 D5): what the analytics session jobs read per property.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_analytics_api::{AnalyticsError, SessionRules, SessionRulesSource};
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::{Db, Tx};
use wrapt_web_api::WebError;

use crate::SCHEMA;
use crate::channels::active_set;
use crate::goals::session_goals;

struct WebRules {
    db: Db,
}

/// The web module's [`SessionRulesSource`]: the property's active channel rule set (the built-in
/// version 1 when none is saved) and its non-archived goals, each resolved to its event match.
/// Read as the system, in one transaction.
#[must_use]
pub fn session_rules_source(db: Db) -> Arc<dyn SessionRulesSource> {
    Arc::new(WebRules { db })
}

#[async_trait]
impl SessionRulesSource for WebRules {
    async fn session_rules(&self, property_id: u16) -> Result<SessionRules, AnalyticsError> {
        let property = i16::try_from(property_id).map_err(|_| AnalyticsError::NotFound)?;
        let cx = Ctx::system("web", Arc::new(SystemClock));
        let fail = |e: &dyn std::fmt::Display| {
            tracing::error!(error = %e, "reading the session rules failed");
            AnalyticsError::Internal
        };
        // Inside a fence hold the read reuses the held transaction (one connection is enough).
        let rules = if let Some(held) = crate::fence::held() {
            let mut tx = held.lock().await;
            read(&mut tx, property).await.map_err(|e| fail(&e))?
        } else {
            let mut tx = Tx::begin(&self.db, SCHEMA, &cx)
                .await
                .map_err(|e| fail(&e))?;
            read(&mut tx, property).await.map_err(|e| fail(&e))?
        };
        Ok(rules)
    }
}

async fn read(tx: &mut Tx, property: i16) -> Result<SessionRules, WebError> {
    let channels = active_set(tx, property).await?;
    let goals = session_goals(tx, property).await?;
    Ok(SessionRules { channels, goals })
}
