//! Goals (plan DT5 D2): create, list, read, patch and archive, with the virtual-event locking
//! of review B1.

use sqlx::postgres::PgConnection;
use sqlx::{Row, types::Json};
use uuid::Uuid;
use wrapt_analytics_api::SessionGoal;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_web_api::events::{GOAL_ARCHIVED, GOAL_CREATED, GOAL_UPDATED};
use wrapt_web_api::{
    CreateGoal, EventDefinition, Goal, GoalDefinition, GoalKind, GoalList, PathDefinition,
    UpdateGoal, VirtualEventDefinition, VirtualEventRule, WebError,
};

use crate::agent_goal::goal_result;
use crate::events::emit_goal;
use crate::service::{Prop, Service, check_version, invalid, invalid_at, unavailable, write_error};
use crate::tool_request::{GoalRequest, Seen, Written};
use crate::validate::{self, Errors};

macro_rules! select {
    ($tail:literal) => {
        concat!(
            "SELECT g.id, g.slug, g.name, g.description, g.kind, g.definition, \
             v.slug AS ve_slug, v.event AS ve_event, v.rules AS ve_rules, g.version, \
             g.created_at, g.created_by, g.updated_at, g.updated_by, g.archived_at \
             FROM web.goal g LEFT JOIN web.virtual_event v ON v.id = g.virtual_event_id ",
            $tail
        )
    };
}

fn goal_from_row(row: &sqlx::postgres::PgRow) -> Result<(Uuid, Goal), WebError> {
    let kind: String = row.try_get("kind").map_err(unavailable)?;
    let kind = GoalKind::parse(&kind).ok_or(WebError::Internal)?;
    let definition: Option<serde_json::Value> = row.try_get("definition").map_err(unavailable)?;
    let ve_slug: Option<String> = row.try_get("ve_slug").map_err(unavailable)?;
    let (definition, matches) = match kind {
        GoalKind::Event => {
            let d: EventDefinition = serde_json::from_value(definition.ok_or(WebError::Internal)?)
                .map_err(unavailable)?;
            let m = validate::definition_match(&GoalDefinition::Event(d.clone()));
            (GoalDefinition::Event(d), m)
        }
        GoalKind::Path => {
            let d: PathDefinition = serde_json::from_value(definition.ok_or(WebError::Internal)?)
                .map_err(unavailable)?;
            let m = validate::definition_match(&GoalDefinition::Path(d.clone()));
            (GoalDefinition::Path(d), m)
        }
        GoalKind::VirtualEvent => {
            let event: String = row.try_get("ve_event").map_err(unavailable)?;
            let rules: Json<Vec<VirtualEventRule>> =
                row.try_get("ve_rules").map_err(unavailable)?;
            let m = validate::virtual_event_match(&event, &rules.0);
            (
                GoalDefinition::VirtualEvent(VirtualEventDefinition {
                    virtual_event: ve_slug.ok_or(WebError::Internal)?,
                }),
                Some(m),
            )
        }
    };
    let id: Uuid = row.try_get("id").map_err(unavailable)?;
    Ok((
        id,
        Goal {
            slug: row.try_get("slug").map_err(unavailable)?,
            name: row.try_get("name").map_err(unavailable)?,
            description: row.try_get("description").map_err(unavailable)?,
            kind,
            definition,
            matches: matches.ok_or(WebError::Internal)?,
            version: row.try_get("version").map_err(unavailable)?,
            created_at: row.try_get("created_at").map_err(unavailable)?,
            created_by: row.try_get("created_by").map_err(unavailable)?,
            updated_at: row.try_get("updated_at").map_err(unavailable)?,
            updated_by: row.try_get("updated_by").map_err(unavailable)?,
            archived_at: row.try_get("archived_at").map_err(unavailable)?,
        },
    ))
}

pub(crate) async fn load_one(
    conn: &mut PgConnection,
    property: i16,
    slug: &str,
) -> Result<(Uuid, Goal), WebError> {
    let row = sqlx::query(select!("WHERE g.property_id = $1 AND g.slug = $2"))
        .bind(property)
        .bind(slug)
        .fetch_optional(&mut *conn)
        .await
        .map_err(unavailable)?
        .ok_or(WebError::NotFound)?;
    goal_from_row(&row)
}

/// Reads the virtual event a goal points at `FOR SHARE`: a concurrent archive of it
/// waits for this transaction, then finds the goal and refuses; an archive that came first is
/// seen here and refuses the goal.
async fn share_virtual_event(
    conn: &mut PgConnection,
    property: i16,
    slug: &str,
) -> Result<Uuid, WebError> {
    let row: Option<(Uuid, Option<Timestamp>)> = sqlx::query_as(
        "SELECT id, archived_at FROM web.virtual_event WHERE property_id = $1 AND slug = $2 \
         FOR SHARE",
    )
    .bind(property)
    .bind(slug)
    .fetch_optional(&mut *conn)
    .await
    .map_err(unavailable)?;
    match row {
        None => Err(invalid_at(
            "/definition/virtual_event",
            "not_found",
            "no such virtual event in this property",
        )),
        Some((_, Some(_))) => Err(invalid_at(
            "/definition/virtual_event",
            "archived",
            "the virtual event is archived",
        )),
        Some((id, None)) => Ok(id),
    }
}

/// Row fields written by create and patch.
struct Stored {
    kind: GoalKind,
    definition: Option<serde_json::Value>,
    virtual_event_id: Option<Uuid>,
}

async fn stored(
    conn: &mut PgConnection,
    property: i16,
    definition: &GoalDefinition,
) -> Result<Stored, WebError> {
    Ok(match definition {
        GoalDefinition::VirtualEvent(v) => Stored {
            kind: GoalKind::VirtualEvent,
            definition: None,
            virtual_event_id: Some(share_virtual_event(conn, property, &v.virtual_event).await?),
        },
        other => Stored {
            kind: other.kind(),
            definition: Some(serde_json::to_value(other).map_err(unavailable)?),
            virtual_event_id: None,
        },
    })
}

impl Service {
    /// Lists a property's goals; archived ones only when `archived` is true.
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn list_goals(
        &self,
        cx: &Ctx,
        property: &str,
        archived: bool,
    ) -> Result<GoalList, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(select!(
            "WHERE g.property_id = $1 AND (g.archived_at IS NOT NULL) = $2 \
             ORDER BY g.name, g.slug"
        ))
        .bind(prop.id)
        .bind(archived)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let items = rows
            .iter()
            .map(|r| goal_from_row(r).map(|(_, g)| g))
            .collect::<Result<_, _>>()?;
        Ok(GoalList { items })
    }

    /// Reads one goal (archived goals too).
    ///
    /// # Errors
    /// Disabled, not found, forbidden or a store failure.
    pub async fn get_goal(&self, cx: &Ctx, property: &str, slug: &str) -> Result<Goal, WebError> {
        self.gate(cx, Action::Read)?;
        let prop = self.property(cx, property).await?;
        let mut tx = self.begin(cx).await?;
        load_one(&mut tx, prop.id, slug).await.map(|(_, g)| g)
    }

    /// Creates a goal.
    ///
    /// # Errors
    /// Validation failures (a missing or archived virtual event is `/definition/virtual_event`),
    /// a slug already used (conflict), agent principals, or a store failure.
    pub async fn create_goal(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
    ) -> Result<Goal, WebError> {
        self.gate(cx, Action::Write)?;
        self.create_goal_as(cx, property, body).await
    }

    /// [`Self::create_goal`] after the caller's own gate.
    pub(crate) async fn create_goal_as(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
    ) -> Result<Goal, WebError> {
        match self.create_goal_ledgered(cx, property, body, None).await? {
            Written::Done(goal) => Ok(goal),
            Written::Replayed(_) | Written::Reused => Err(WebError::Internal),
        }
    }

    /// Creates a goal; with a request, replays it first and records its result in the same
    /// transaction as the goal.
    pub(crate) async fn create_goal_ledgered(
        &self,
        cx: &Ctx,
        property: &str,
        body: CreateGoal,
        request: Option<&GoalRequest>,
    ) -> Result<Written<Goal>, WebError> {
        validate::create_goal(&body).map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        let now = cx.now();
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let user = cx.actor().user_id().as_uuid();
        let id = Uuid::now_v7();
        let mut tx = self.begin_write(cx).await?;
        if let Some(request) = request {
            match request.load(&mut tx).await? {
                Seen::Nothing => {}
                Seen::Same(value) => return Ok(Written::Replayed(value)),
                Seen::Reused => return Ok(Written::Reused),
            }
        }
        let s = stored(&mut tx, prop.id, &body.definition).await?;
        sqlx::query(
            "INSERT INTO web.goal (id, property_id, slug, name, description, kind, definition, \
             virtual_event_id, version, created_at, updated_at, created_by, created_via, \
             updated_by, updated_via) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 1, $9, $9, $10, $11, $10, $11)",
        )
        .bind(id)
        .bind(prop.id)
        .bind(&body.slug)
        .bind(&body.name)
        .bind(&body.description)
        .bind(s.kind.as_str())
        .bind(&s.definition)
        .bind(s.virtual_event_id)
        .bind(now)
        .bind(user)
        .bind(&via)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        let (_, goal) = load_one(&mut tx, prop.id, &body.slug).await?;
        emit_goal(
            &self.deps.events,
            &mut tx,
            GOAL_CREATED,
            &prop.slug,
            prop.project,
            id,
            &goal,
        )
        .await?;
        if let Some(request) = request {
            let value = goal_result("applied", &prop.slug, &goal)?;
            request.record(&mut tx, cx, &value).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Written::Done(goal))
    }

    /// Changes a goal's name, description or definition.
    ///
    /// # Errors
    /// A named slug (`/slug`, 422), validation failures, a stale version, an archived goal
    /// (conflict), not found, agent principals, or a store failure.
    pub async fn update_goal(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        patch: UpdateGoal,
        expected: Option<Version>,
    ) -> Result<Goal, WebError> {
        self.gate(cx, Action::Write)?;
        self.update_goal_as(cx, property, slug, patch, expected)
            .await
    }

    /// [`Self::update_goal`] after the caller's own gate.
    pub(crate) async fn update_goal_as(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        patch: UpdateGoal,
        expected: Option<Version>,
    ) -> Result<Goal, WebError> {
        match self
            .update_goal_ledgered(cx, property, slug, patch, expected, None)
            .await?
        {
            Written::Done(goal) => Ok(goal),
            Written::Replayed(_) | Written::Reused => Err(WebError::Internal),
        }
    }

    /// Changes a goal; with a request, replays it first and records its result in the same
    /// transaction as the change.
    pub(crate) async fn update_goal_ledgered(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        patch: UpdateGoal,
        expected: Option<Version>,
        request: Option<&GoalRequest>,
    ) -> Result<Written<Goal>, WebError> {
        let mut e = Errors::default();
        validate::immutable_slug(&mut e, patch.slug.is_some());
        validate::patch_text(&mut e, patch.name.as_deref(), patch.description.as_deref());
        if let Some(d) = &patch.definition {
            let kind = patch.kind.unwrap_or_else(|| d.kind());
            validate::definition(&mut e, kind, d);
        } else if patch.kind.is_some() {
            e.add("/definition", "required", "a new kind needs its definition");
        }
        e.finish().map_err(invalid)?;
        let prop = self.property_w(cx, property).await?;
        let mut tx = self.begin_write(cx).await?;
        // The request's advisory lock comes first of all the locks; only ledgered calls take it.
        if let Some(request) = request {
            match request.load(&mut tx).await? {
                Seen::Nothing => {}
                Seen::Same(value) => return Ok(Written::Replayed(value)),
                Seen::Reused => return Ok(Written::Reused),
            }
        }
        // Lock order (DT5a follow-up): a virtual-event PATCH locks its row and then bumps the
        // goals that use it, so every goal path takes the virtual event first (`FOR SHARE`) and
        // the goal row after it. The goal's current virtual event is read unlocked, locked, and
        // checked again once the goal row is held; a new target is locked by `stored` below,
        // after the goal row, only when it differs, so lock it here too.
        let pointed: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT virtual_event_id FROM web.goal WHERE property_id = $1 AND slug = $2",
        )
        .bind(prop.id)
        .bind(slug)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let pointed = pointed.ok_or(WebError::NotFound)?.0;
        if let Some(ve) = pointed {
            sqlx::query("SELECT id FROM web.virtual_event WHERE id = $1 FOR SHARE")
                .bind(ve)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
        if let Some(GoalDefinition::VirtualEvent(v)) = &patch.definition {
            share_virtual_event(&mut tx, prop.id, &v.virtual_event).await?;
        }
        let (id, current) = lock_goal(&mut tx, &prop, slug, expected).await?;
        let still: (Option<Uuid>,) =
            sqlx::query_as("SELECT virtual_event_id FROM web.goal WHERE id = $1")
                .bind(id)
                .fetch_one(&mut *tx)
                .await
                .map_err(unavailable)?;
        if still.0 != pointed {
            // Re-pointed by a concurrent patch between the read and the lock.
            return Err(WebError::PreconditionFailed {
                current: current.version,
            });
        }
        let (name, description) = (
            patch.name.unwrap_or(current.name),
            patch.description.unwrap_or(current.description),
        );
        let s = match &patch.definition {
            Some(d) => stored(&mut tx, prop.id, d).await?,
            None => match &current.definition {
                GoalDefinition::VirtualEvent(v) => {
                    // Keep the reference; a still-pointed-at virtual event may be archived by
                    // now, which does not matter for a goal that is not re-pointed.
                    let ve: (Uuid,) = sqlx::query_as(
                        "SELECT id FROM web.virtual_event WHERE property_id = $1 AND slug = $2",
                    )
                    .bind(prop.id)
                    .bind(&v.virtual_event)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
                    Stored {
                        kind: GoalKind::VirtualEvent,
                        definition: None,
                        virtual_event_id: Some(ve.0),
                    }
                }
                other => Stored {
                    kind: other.kind(),
                    definition: Some(serde_json::to_value(other).map_err(unavailable)?),
                    virtual_event_id: None,
                },
            },
        };
        let next = current.version.next().ok_or(WebError::Internal)?;
        sqlx::query(
            "UPDATE web.goal SET name = $2, description = $3, kind = $4, definition = $5, \
             virtual_event_id = $6, version = $7, updated_at = $8, updated_by = $9, \
             updated_via = $10 WHERE id = $1",
        )
        .bind(id)
        .bind(&name)
        .bind(&description)
        .bind(s.kind.as_str())
        .bind(&s.definition)
        .bind(s.virtual_event_id)
        .bind(next)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .execute(&mut *tx)
        .await
        .map_err(write_error)?;
        let (_, goal) = load_one(&mut tx, prop.id, slug).await?;
        emit_goal(
            &self.deps.events,
            &mut tx,
            GOAL_UPDATED,
            &prop.slug,
            prop.project,
            id,
            &goal,
        )
        .await?;
        if let Some(request) = request {
            let value = goal_result("applied", &prop.slug, &goal)?;
            request.record(&mut tx, cx, &value).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Written::Done(goal))
    }

    /// Archives a goal. Archiving an archived goal changes nothing.
    ///
    /// # Errors
    /// Not found, agent principals or a store failure.
    pub async fn archive_goal(
        &self,
        cx: &Ctx,
        property: &str,
        slug: &str,
        expected: Option<Version>,
    ) -> Result<Goal, WebError> {
        self.gate(cx, Action::Write)?;
        let prop = self.property_w(cx, property).await?;
        let mut tx = self.begin_write(cx).await?;
        let row = sqlx::query(
            "SELECT id, version, archived_at FROM web.goal WHERE property_id = $1 AND slug = $2 \
             FOR UPDATE",
        )
        .bind(prop.id)
        .bind(slug)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(WebError::NotFound)?;
        let id: Uuid = row.try_get("id").map_err(unavailable)?;
        let version: Version = row.try_get("version").map_err(unavailable)?;
        let archived: Option<Timestamp> = row.try_get("archived_at").map_err(unavailable)?;
        if archived.is_some() {
            let (_, goal) = load_one(&mut tx, prop.id, slug).await?;
            return Ok(goal);
        }
        check_version(expected, version)?;
        let now = cx.now();
        sqlx::query(
            "UPDATE web.goal SET archived_at = $2, version = $3, updated_at = $2, updated_by = $4, \
             updated_via = $5 WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(version.next().ok_or(WebError::Internal)?)
        .bind(cx.actor().user_id().as_uuid())
        .bind(serde_json::to_value(cx.actor()).map_err(unavailable)?)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let (_, goal) = load_one(&mut tx, prop.id, slug).await?;
        emit_goal(
            &self.deps.events,
            &mut tx,
            GOAL_ARCHIVED,
            &prop.slug,
            prop.project,
            id,
            &goal,
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(goal)
    }
}

/// The property's non-archived goals as the session job sees them (slug and resolved event
/// match), by slug. Uses the same row decoding and resolution as the goal reads.
pub(crate) async fn session_goals(
    conn: &mut PgConnection,
    property: i16,
) -> Result<Vec<SessionGoal>, WebError> {
    let rows = sqlx::query(select!(
        "WHERE g.property_id = $1 AND g.archived_at IS NULL ORDER BY g.slug"
    ))
    .bind(property)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            goal_from_row(r).map(|(_, g)| SessionGoal {
                slug: g.slug,
                matches: g.matches,
            })
        })
        .collect()
}

/// The property's non-archived goals with their ids, by slug (the goal metrics sync reads
/// these; the creator is on the goal).
pub(crate) async fn live_goals(
    conn: &mut PgConnection,
    property: i16,
) -> Result<Vec<(Uuid, Goal)>, WebError> {
    let rows = sqlx::query(select!(
        "WHERE g.property_id = $1 AND g.archived_at IS NULL ORDER BY g.slug"
    ))
    .bind(property)
    .fetch_all(&mut *conn)
    .await
    .map_err(unavailable)?;
    rows.iter().map(goal_from_row).collect()
}

/// Locks the goal row and checks the caller's version; an archived goal is a conflict.
async fn lock_goal(
    conn: &mut PgConnection,
    prop: &Prop,
    slug: &str,
    expected: Option<Version>,
) -> Result<(Uuid, Goal), WebError> {
    let locked: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM web.goal WHERE property_id = $1 AND slug = $2 FOR UPDATE")
            .bind(prop.id)
            .bind(slug)
            .fetch_optional(&mut *conn)
            .await
            .map_err(unavailable)?;
    locked.ok_or(WebError::NotFound)?;
    let (id, goal) = load_one(conn, prop.id, slug).await?;
    check_version(expected, goal.version)?;
    if goal.archived_at.is_some() {
        return Err(WebError::Conflict("archived".to_owned()));
    }
    Ok((id, goal))
}
