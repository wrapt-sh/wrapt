//! Virtual events (plan DT5 D3): create, list, read, patch and archive. Archiving takes the row
//! `FOR UPDATE` and then refuses while a non-archived goal uses it.

use sqlx::postgres::PgConnection;
use sqlx::{Row, types::Json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_web_api::{
    CreateVirtualEvent, UpdateVirtualEvent, VirtualEvent, VirtualEventBase, VirtualEventList,
    VirtualEventRule, WebError,
};

use crate::service::{Service, check_version, invalid, unavailable, write_error};
use crate::validate::{self, Errors};

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT id, slug, name, description, event, rules, version, created_at, created_by, \
             updated_at, updated_by, archived_at FROM web.virtual_event ",
            $tail
        )
    };
}

fn from_row(row: &sqlx::postgres::PgRow) -> Result<(Uuid, VirtualEvent), WebError> {
    let event: String = row.try_get("event").map_err(unavailable)?;
    let rules: Json<Vec<VirtualEventRule>> = row.try_get("rules").map_err(unavailable)?;
    let matches = validate::virtual_event_match(&event, &rules.0);
    Ok((
        row.try_get("id").map_err(unavailable)?,
        VirtualEvent {
            slug: row.try_get("slug").map_err(unavailable)?,
            name: row.try_get("name").map_err(unavailable)?,
            description: row.try_get("description").map_err(unavailable)?,
            event: VirtualEventBase::parse(&event).ok_or(WebError::Internal)?,
            rules: rules.0,
            matches,
            version: row.try_get("version").map_err(unavailable)?,
            created_at: row.try_get("created_at").map_err(unavailable)?,
            created_by: row.try_get("created_by").map_err(unavailable)?,
            updated_at: row.try_get("updated_at").map_err(unavailable)?,
            updated_by: row.try_get("updated_by").map_err(unavailable)?,
            archived_at: row.try_get("archived_at").map_err(unavailable)?,
        },
    ))
}

async fn load_one(
    conn: &mut PgConnection,
    property: i16,
    slug: &str,
) -> Result<(Uuid, VirtualEvent), WebError> {
    let row = sqlx::query(select!("WHERE property_id = $1 AND slug = $2"))
        .bind(property)
        .bind(slug)
        .fetch_optional(&mut *conn)
        .await
        .map_err(unavailable)?
        .ok_or(WebError::NotFound)?;
    from_row(&row)
}

impl Service {
    /// Lists a property's virtual events; archived ones only when `archived` is true.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn list_virtual_events(
        &self,
        cx: &Ctx,
        property: &str,
        archived: bool,
    ) -> Result<VirtualEventList, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(select!(
            "WHERE property_id = $1 AND (archived_at IS NOT NULL) = $2 ORDER BY name, slug"
        ))
        .bind(prop.id)
        .bind(archived)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let items = rows
            .iter()
            .map(|r| from_row(r).map(|(_, v)| v))
            .collect::<Result<_, _>>()?;
        Ok(VirtualEventList { items })
    }

    /// Reads one virtual event (archived ones too).
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn get_virtual_event(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
    ) -> Result<VirtualEvent, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        load_one(&mut tx, prop.id, slug).await.map(|(_, v)| v)
    }

    /// Creates a virtual event.
    ///
    /// # Errors
    /// Validation failures, a slug already used (conflict), agent principals or a store failure.
    pub async fn create_virtual_event(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateVirtualEvent,
    ) -> Result<VirtualEvent, WebError> {
        self.gate(cx, Action::Write)?;
        validate::create_virtual_event(&body).map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let user = cx.actor().user_id().as_uuid();
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "INSERT INTO web.virtual_event (id, property_id, slug, name, description, event, \
             rules, version, created_at, updated_at, created_by, created_via, updated_by, \
             updated_via) VALUES ($1, $2, $3, $4, $5, $6, $7, 1, $8, $8, $9, $10, $9, $10)",
        )
        .bind(Uuid::now_v7())
        .bind(prop.id)
        .bind(&body.slug)
        .bind(&body.name)
        .bind(&body.description)
        .bind(body.event.as_str())
        .bind(Json(&body.rules))
        .bind(cx.now())
        .bind(user)
        .bind(&via)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        let (_, made) = load_one(&mut tx, prop.id, &body.slug).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(made)
    }

    /// Changes a virtual event's name, description, base event or rules.
    ///
    /// # Errors
    /// A named slug (`/slug`, 422), validation failures, a stale version, an archived virtual
    /// event (conflict), not found, agent principals or a store failure.
    pub async fn update_virtual_event(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        patch: UpdateVirtualEvent,
        expected: Option<Version>,
    ) -> Result<VirtualEvent, WebError> {
        self.gate(cx, Action::Write)?;
        let mut e = Errors::default();
        validate::immutable_slug(&mut e, patch.slug.is_some());
        validate::patch_text(&mut e, patch.name.as_deref(), patch.description.as_deref());
        if let Some(rules) = &patch.rules {
            validate::rules(&mut e, rules);
        }
        e.finish().map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        let mut tx = self.begin_write(cx).await?;
        let (id, current) = lock(&mut tx, prop.id, slug, expected).await?;
        if current.archived_at.is_some() {
            return Err(WebError::Conflict("archived".to_owned()));
        }
        let next = current.version.next().ok_or(WebError::Internal)?;
        sqlx::query(
            "UPDATE web.virtual_event SET name = $2, description = $3, event = $4, rules = $5, \
             version = $6, updated_at = $7, updated_by = $8, updated_via = $9 WHERE id = $1",
        )
        .bind(id)
        .bind(patch.name.as_deref().unwrap_or(&current.name))
        .bind(patch.description.as_deref().unwrap_or(&current.description))
        .bind(patch.event.unwrap_or(current.event).as_str())
        .bind(Json(patch.rules.as_ref().unwrap_or(&current.rules)))
        .bind(next)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        let matching_changed = patch.event.is_some_and(|e| e != current.event)
            || patch.rules.as_ref().is_some_and(|r| *r != current.rules);
        if matching_changed {
            // Goals resolve their `matches` from this row, so their version (the ETag and
            // `If-Match` token) moves with it, and consumers hear about it.
            let rows: Vec<(String,)> = sqlx::query_as(
                "UPDATE web.goal SET version = version + 1, updated_at = $2, updated_by = $3, \
                 updated_via = $4 WHERE virtual_event_id = $1 AND archived_at IS NULL \
                 RETURNING slug",
            )
            .bind(id)
            .bind(cx.now())
            .bind(cx.actor().user_id().as_uuid())
            .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            for (goal_slug,) in rows {
                let (goal_id, goal) = crate::goals::load_one(&mut tx, prop.id, &goal_slug).await?;
                crate::events::emit_goal(
                    &self.deps.events,
                    &mut tx,
                    wrapt_web_api::events::GOAL_UPDATED,
                    &prop.slug,
                    prop.project,
                    goal_id,
                    &goal,
                )
                .await?;
            }
        }
        let (_, made) = load_one(&mut tx, prop.id, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(made)
    }

    /// Archives a virtual event. Archiving an archived one changes nothing.
    ///
    /// # Errors
    /// `Conflict("in_use")` while a non-archived goal uses it; not found; agent principals; a
    /// store failure.
    pub async fn archive_virtual_event(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        expected: Option<Version>,
    ) -> Result<VirtualEvent, WebError> {
        self.gate(cx, Action::Write)?;
        let prop = self.property_w(cx, property).await?;
        let mut tx = self.begin_write(cx).await?;
        // FOR UPDATE first: a goal being created on this virtual event holds it FOR SHARE, so
        // this waits for that transaction and the check below then sees its goal.
        let (id, current) = lock(&mut tx, prop.id, slug, None).await?;
        if current.archived_at.is_some() {
            return Ok(current);
        }
        check_version(expected, current.version)?;
        let used: Option<(Uuid,)> = sqlx::query_as(
            "SELECT id FROM web.goal WHERE virtual_event_id = $1 AND archived_at IS NULL LIMIT 1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if used.is_some() {
            return Err(WebError::Conflict("in_use".to_owned()));
        }
        let now: Timestamp = cx.now();
        sqlx::query(
            "UPDATE web.virtual_event SET archived_at = $2, version = $3, updated_at = $2, \
             updated_by = $4, updated_via = $5 WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(current.version.next().ok_or(WebError::Internal)?)
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (_, made) = load_one(&mut tx, prop.id, slug).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(made)
    }
}

/// Locks the row `FOR UPDATE`, reads it and checks the caller's version.
async fn lock(
    conn: &mut PgConnection,
    property: i16,
    slug: &str,
    expected: Option<Version>,
) -> Result<(Uuid, VirtualEvent), WebError> {
    let locked: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM web.virtual_event WHERE property_id = $1 AND slug = $2 FOR UPDATE",
    )
    .bind(property)
    .bind(slug)
    .fetch_optional(&mut *conn)
    .await
    .map_err(unavailable)?;
    locked.ok_or(WebError::NotFound)?;
    let (id, v) = load_one(conn, property, slug).await?;
    check_version(expected, v.version)?;
    Ok((id, v))
}
