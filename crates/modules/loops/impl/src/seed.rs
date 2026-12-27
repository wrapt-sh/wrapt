//! The development seed: a fictional loop for the seed admin (an active *Weekly work digest*),
//! created through the service like any caller's. A second run creates nothing.

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_loops_api::{CreateLoop, LoopDefinition, LoopsError, LoopsService, PublishLoop};

use crate::service::{Service, unavailable};
use crate::{LoopsDeps, SCHEMA};

/// What the seed needs from other modules.
#[derive(Debug, Clone, Default)]
pub struct SeedInputs {
    /// The id of a Notes space the digest writes into. Without one the digest is not seeded.
    pub notes_space: Option<String>,
}

const DIGEST: &str = "Weekly work digest";

/// Seeds the development loops that do not exist yet, as `cx` (the seeded admin).
///
/// # Errors
/// [`LoopsError`] when a create is refused or the database fails.
pub async fn seed(deps: &LoopsDeps, cx: &Ctx, inputs: SeedInputs) -> Result<(), LoopsError> {
    let service = Service::new(deps.clone());
    if let Some(space) = inputs.notes_space
        && !exists(deps, cx, DIGEST).await?
    {
        let created = service
            .create(
                cx,
                CreateLoop {
                    project: None,
                    name: DIGEST.to_owned(),
                    task_ref: None,
                    definition: LoopDefinition {
                        template: Some("weekly_digest".to_owned()),
                        inputs: json!({"space": space, "period_days": 7})
                            .as_object()
                            .cloned()
                            .unwrap_or_default(),
                        ..LoopDefinition::default()
                    },
                    keep_unavailable_plugin_tools: false,
                },
            )
            .await?;
        // Active when the digest's body is registered; otherwise it stays a draft and the next
        // seed run (or a person) publishes it.
        let key = created.loop_.key;
        let access = service.effective_access(cx, &key).await?;
        match service
            .publish(
                cx,
                &key,
                PublishLoop {
                    access_digest: access.digest,
                },
                None,
            )
            .await
        {
            Ok(_) | Err(LoopsError::ClassUnavailable(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Whether a live loop already has `name`, whoever may read it.
async fn exists(deps: &LoopsDeps, cx: &Ctx, name: &str) -> Result<bool, LoopsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM loops.loop WHERE name = $1 AND deleted_at IS NULL LIMIT 1",
    )
    .bind(name)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    Ok(found.is_some())
}
