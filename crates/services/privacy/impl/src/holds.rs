//! Legal holds (plan D6): place and release (admin, step-up, audited), the list, and the
//! snapshot handlers receive.

use std::str::FromStr;

use serde_json::json;
use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_db::DbError;
use wrapt_events::AuditCategory;
use wrapt_graph::ResolveState;
use wrapt_privacy_api::{HoldView, LegalHolds};

use crate::audit;
use crate::error::{AdminResult, PrivacyAdminError};
use crate::rows::clip;
use crate::service::Privacy;

type HoldRow = (
    Uuid,
    Uuid,
    String,
    String,
    Uuid,
    Timestamp,
    Option<Uuid>,
    Option<Timestamp>,
    Option<String>,
);

const HOLD_SELECT: &str = "SELECT id, entity_id, entity_ref, reason, placed_by, placed_at, \
    released_by, released_at, release_reason FROM privacy.legal_hold";

fn view(r: HoldRow) -> HoldView {
    HoldView {
        id: r.0,
        entity_id: r.1,
        entity_ref: r.2,
        reason: r.3,
        placed_by: r.4,
        placed_at: r.5,
        released_by: r.6,
        released_at: r.7,
        release_reason: r.8,
    }
}

fn reason_text(reason: &str) -> AdminResult<String> {
    let reason = reason.trim();
    if reason.is_empty() || reason.chars().count() > 2_000 {
        return Err(PrivacyAdminError::invalid(
            "/reason",
            "must have 1 to 2000 characters",
        ));
    }
    Ok(reason.to_owned())
}

impl Privacy {
    /// Places a legal hold on the entity `entity_ref` names (resolved through the graph as the
    /// system). Entity-backed handlers then skip it.
    ///
    /// # Errors
    /// [`PrivacyAdminError::NotFound`] for an unknown entity; [`PrivacyAdminError::Conflict`]
    /// when it is held already; [`PrivacyAdminError::Invalid`]; step-up.
    pub async fn place_hold(
        &self,
        cx: &Ctx,
        entity_ref: &str,
        reason: &str,
    ) -> AdminResult<HoldView> {
        self.admin_step_up(cx)?;
        let reason = reason_text(reason)?;
        let parsed = Ref::from_str(entity_ref.trim())
            .map_err(|_| PrivacyAdminError::invalid("/entity_ref", "is not a valid reference"))?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let resolution = self
            .0
            .graph
            .resolve_one(&mut tx, &Principal::system(), &parsed)
            .await?;
        let (Some(entity_id), false) =
            (resolution.id, resolution.state == ResolveState::Unavailable)
        else {
            return Err(PrivacyAdminError::NotFound);
        };
        let stored_ref = resolution
            .canonical_ref
            .map_or_else(|| entity_ref.trim().to_owned(), |r| r.to_string());
        let id = Uuid::now_v7();
        let inserted = sqlx::query(
            "INSERT INTO privacy.legal_hold (id, entity_id, entity_ref, reason, placed_by, \
             placed_at) VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id)
        .bind(entity_id)
        .bind(clip(&stored_ref, 300))
        .bind(reason)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            return Err(match DbError::from_sqlx(e) {
                DbError::Conflict { .. } => {
                    PrivacyAdminError::Conflict("the entity is already under legal hold".to_owned())
                }
                other => other.into(),
            });
        }
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.hold.place",
            None,
            json!({"hold_id": id.to_string(), "entity_id": entity_id.to_string()}),
        )
        .await?;
        let sql = format!("{HOLD_SELECT} WHERE id = $1");
        let row: HoldRow = sqlx::query_as(AssertSqlSafe(sql))
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(view(row))
    }

    /// Releases a hold.
    ///
    /// # Errors
    /// [`PrivacyAdminError::NotFound`]; [`PrivacyAdminError::Conflict`] when already released;
    /// step-up.
    pub async fn release_hold(&self, cx: &Ctx, id: Uuid, reason: &str) -> AdminResult<HoldView> {
        self.admin_step_up(cx)?;
        let reason = reason_text(reason)?;
        let now = cx.now();
        let mut tx = self.begin(cx).await?;
        let current: HoldRow = sqlx::query_as(AssertSqlSafe(format!(
            "{HOLD_SELECT} WHERE id = $1 FOR UPDATE"
        )))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(PrivacyAdminError::NotFound)?;
        if current.7.is_some() {
            return Err(PrivacyAdminError::Conflict(
                "the hold is already released".to_owned(),
            ));
        }
        sqlx::query(
            "UPDATE privacy.legal_hold SET released_by = $2, released_at = $3, \
             release_reason = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(cx.principal().user_id.as_uuid())
        .bind(now)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        audit::record(
            &mut tx,
            cx,
            AuditCategory::Security,
            "privacy.hold.release",
            None,
            json!({"hold_id": id.to_string(), "entity_id": current.1.to_string()}),
        )
        .await?;
        let row: HoldRow = sqlx::query_as(AssertSqlSafe(format!("{HOLD_SELECT} WHERE id = $1")))
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(view(row))
    }

    /// Every hold, newest first (released ones included).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`].
    pub async fn holds(&self, cx: &Ctx) -> AdminResult<Vec<HoldView>> {
        Self::admin(cx)?;
        let mut tx = self.read_tx().await?;
        let sql = format!("{HOLD_SELECT} ORDER BY id DESC");
        let rows: Vec<HoldRow> = sqlx::query_as(AssertSqlSafe(sql))
            .fetch_all(&mut *tx)
            .await?;
        Ok(rows.into_iter().map(view).collect())
    }

    /// The entities under legal hold now.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] when the database cannot be reached.
    pub async fn snapshot_holds(&self) -> AdminResult<LegalHolds> {
        let mut tx = self.lookup_tx().await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT entity_id FROM privacy.legal_hold WHERE released_at IS NULL",
        )
        .fetch_all(&mut *tx)
        .await?;
        Ok(LegalHolds::new(ids))
    }
}
