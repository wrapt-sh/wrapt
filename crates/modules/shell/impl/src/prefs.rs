//! Preferences (plan D13): `shell.user_pref` and the user's channel choices in
//! `shell.notification_pref`. A user without a row has the defaults (version 1); the first
//! change creates the row at version 2, so a client that read the defaults can still send
//! `If-Match: "1"`.
//!
//! The JSON shape is a superset of the SPA's provisional `Preferences { theme? }`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_core::time::SystemClock;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Db, Tx};
use wrapt_shell_api::{Channel, InboxClass, ShellError};

use crate::access::{Level, require_personal};
use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps, ShellRegistry};

/// The most recent references kept.
pub(crate) const MAX_RECENT_REFS: usize = 50;

/// The colour theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    /// Follow the system.
    System,
    /// Light.
    Light,
    /// Dark.
    Dark,
}

impl Theme {
    const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "system" => Some(Self::System),
            "light" => Some(Self::Light),
            "dark" => Some(Self::Dark),
            _ => None,
        }
    }
}

/// A daily window in which email waits, local time, `HH:MM`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QuietHours {
    /// When it starts, `HH:MM`.
    pub start: String,
    /// When it ends, `HH:MM`.
    pub end: String,
}

/// A person's preferences.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Preferences {
    /// The colour theme.
    pub theme: Theme,
    /// Whether single-key shortcuts are on.
    pub single_key_shortcuts: bool,
    /// An IANA time zone; absent: the one the identity has.
    pub time_zone: Option<String>,
    /// ISO weekdays that are working days (1 is Monday), ascending.
    pub working_days: Vec<u8>,
    /// When the email digest goes out, `HH:MM`.
    pub digest_time: String,
    /// When email waits.
    pub quiet_hours: Option<QuietHours>,
    /// Deprecated (home-launchpad HL1): recent items live in `GET /api/v1/me/visits`; this
    /// member is still stored and is removed after one release. The references opened most
    /// recently, newest first, at most 50.
    #[schema(deprecated)]
    pub recent_refs: Vec<String>,
    /// The person's channel choices: `{class or type id: {channel: on}}`, the channel being
    /// `in_app`, `email_immediate`, `email_digest`, `push` or `slack`. In-app is always on.
    pub notifications: BTreeMap<String, BTreeMap<String, bool>>,
    /// The version (the `ETag`).
    pub version: i64,
}

impl Preferences {
    fn defaults() -> Self {
        Self {
            theme: Theme::System,
            single_key_shortcuts: true,
            time_zone: None,
            working_days: vec![1, 2, 3, 4, 5],
            digest_time: "08:30".to_owned(),
            quiet_hours: None,
            recent_refs: Vec::new(),
            notifications: BTreeMap::new(),
            version: 1,
        }
    }
}

/// A change to the preferences; an absent member keeps its value, `null` clears the nullable
/// ones.
#[derive(Debug, Clone, Default)]
pub(crate) struct PreferencesPatch {
    pub theme: Option<String>,
    pub single_key_shortcuts: Option<bool>,
    pub time_zone: Option<Option<String>>,
    pub working_days: Option<Vec<i64>>,
    pub digest_time: Option<String>,
    pub quiet_hours: Option<Option<QuietHours>>,
    pub recent_refs: Option<Vec<String>>,
    pub notifications: Option<BTreeMap<String, BTreeMap<String, Option<bool>>>>,
}

impl PreferencesPatch {
    fn is_empty(&self) -> bool {
        self.theme.is_none()
            && self.single_key_shortcuts.is_none()
            && self.time_zone.is_none()
            && self.working_days.is_none()
            && self.digest_time.is_none()
            && self.quiet_hours.is_none()
            && self.recent_refs.is_none()
            && self.notifications.is_none()
    }
}

/// Why a preferences change failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PrefsError {
    /// A shell error.
    Shell(ShellError),
    /// Fields that are not acceptable, with their JSON pointers.
    Fields(Vec<FieldError>),
}

impl From<ShellError> for PrefsError {
    fn from(error: ShellError) -> Self {
        Self::Shell(error)
    }
}

/// `HH:MM`, 00:00 to 23:59.
pub(crate) fn is_time_of_day(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && [0, 1, 3, 4].iter().all(|i| b[*i].is_ascii_digit())
        && text[..2].parse::<u8>().is_ok_and(|h| h < 24)
        && text[3..].parse::<u8>().is_ok_and(|m| m < 60)
}

fn field(pointer: impl Into<String>, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// The patch, checked and normalized.
#[derive(Debug)]
struct Checked {
    theme: Option<Theme>,
    working_days: Option<Vec<i64>>,
    notifications: Vec<(String, Channel, Option<bool>)>,
}

fn check(patch: &PreferencesPatch, registry: &ShellRegistry) -> Result<Checked, Vec<FieldError>> {
    let mut errors = Vec::new();
    let theme = patch.theme.as_deref().and_then(|t| {
        let theme = Theme::parse(t);
        if theme.is_none() {
            errors.push(field(
                "/theme",
                "invalid",
                "Expected system, light or dark.",
            ));
        }
        theme
    });
    if let Some(Some(zone)) = &patch.time_zone
        && (zone.len() > 64 || jiff::tz::TimeZone::get(zone).is_err())
    {
        errors.push(field(
            "/time_zone",
            "invalid",
            "Expected an IANA time zone such as Europe/Berlin.",
        ));
    }
    let working_days = patch.working_days.as_ref().and_then(|days| {
        let unique: BTreeSet<i64> = days.iter().copied().collect();
        let ok = !days.is_empty()
            && unique.len() == days.len()
            && days.iter().all(|d| (1..=7).contains(d));
        if !ok {
            errors.push(field(
                "/working_days",
                "invalid",
                "Expected distinct ISO weekdays from 1 (Monday) to 7 (Sunday).",
            ));
            return None;
        }
        Some(unique.into_iter().collect())
    });
    if let Some(time) = &patch.digest_time
        && !is_time_of_day(time)
    {
        errors.push(field("/digest_time", "invalid", "Expected HH:MM."));
    }
    if let Some(Some(q)) = &patch.quiet_hours {
        if !is_time_of_day(&q.start) {
            errors.push(field("/quiet_hours/start", "invalid", "Expected HH:MM."));
        }
        if !is_time_of_day(&q.end) {
            errors.push(field("/quiet_hours/end", "invalid", "Expected HH:MM."));
        }
    }
    if let Some(refs) = &patch.recent_refs {
        if refs.len() > MAX_RECENT_REFS {
            errors.push(field(
                "/recent_refs",
                "too_long",
                "At most 50 references are kept.",
            ));
        }
        for (i, text) in refs.iter().enumerate() {
            let canonical =
                text.len() <= 300 && text.parse::<Ref>().is_ok_and(|r| r.to_string() == *text);
            if !canonical {
                errors.push(field(
                    format!("/recent_refs/{i}"),
                    "invalid",
                    "Expected a canonical reference such as T-205.",
                ));
            }
        }
    }
    let mut notifications = Vec::new();
    for (key, channels) in patch.notifications.iter().flatten() {
        let known = if key.contains('.') {
            registry.spec(key).is_some()
        } else {
            key.parse::<InboxClass>().is_ok()
        };
        if !known {
            errors.push(field(
                format!("/notifications/{key}"),
                "unknown",
                "Expected an inbox class or a registered type id.",
            ));
            continue;
        }
        for (name, enabled) in channels {
            match name.parse::<Channel>() {
                Err(_) => errors.push(field(
                    format!("/notifications/{key}/{name}"),
                    "unknown",
                    "Expected in_app, email_immediate, email_digest, push or slack.",
                )),
                Ok(Channel::InApp) if *enabled == Some(false) => errors.push(field(
                    format!("/notifications/{key}/in_app"),
                    "forbidden",
                    "In-app notifications cannot be turned off.",
                )),
                Ok(channel) => notifications.push((key.clone(), channel, *enabled)),
            }
        }
    }
    if errors.is_empty() {
        Ok(Checked {
            theme,
            working_days,
            notifications,
        })
    } else {
        Err(errors)
    }
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    theme: String,
    single_key_shortcuts: bool,
    time_zone: Option<String>,
    working_days: Vec<i64>,
    digest_time: String,
    quiet_hours: Option<serde_json::Value>,
    recent_refs: Vec<String>,
    version: Version,
}

const ROW_COLUMNS: &str = "theme, single_key_shortcuts, time_zone, working_days, \
    to_char(digest_time, 'HH24:MI') AS digest_time, quiet_hours, recent_refs, version";

impl Row {
    fn into_prefs(self, notifications: BTreeMap<String, BTreeMap<String, bool>>) -> Preferences {
        Preferences {
            theme: Theme::parse(&self.theme).unwrap_or(Theme::System),
            single_key_shortcuts: self.single_key_shortcuts,
            time_zone: self.time_zone,
            working_days: self
                .working_days
                .into_iter()
                .filter_map(|d| u8::try_from(d).ok())
                .collect(),
            digest_time: self.digest_time,
            quiet_hours: self
                .quiet_hours
                .and_then(|v| serde_json::from_value(v).ok()),
            recent_refs: self.recent_refs,
            notifications,
            version: self.version.get(),
        }
    }
}

async fn notifications_of(
    tx: &mut Tx,
    user: UserId,
) -> Result<BTreeMap<String, BTreeMap<String, bool>>, ShellError> {
    let rows: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT type_or_class, channel, enabled FROM shell.notification_pref WHERE user_id = $1",
    )
    .bind(user.as_uuid())
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    let mut out: BTreeMap<String, BTreeMap<String, bool>> = BTreeMap::new();
    for (key, channel, enabled) in rows {
        out.entry(key).or_default().insert(channel, enabled);
    }
    Ok(out)
}

async fn read_in(tx: &mut Tx, user: UserId) -> Result<Preferences, ShellError> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS} FROM shell.user_pref WHERE user_id = $1"
    )))
    .bind(user.as_uuid())
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let notifications = notifications_of(tx, user).await?;
    Ok(match row {
        Some(row) => row.into_prefs(notifications),
        None => Preferences {
            notifications,
            ..Preferences::defaults()
        },
    })
}

/// The preferences of `user`: the defaults when there is no row. The bootstrap calls it.
///
/// # Errors
/// [`ShellError::Internal`] for a storage failure.
pub async fn preferences_for(db: &Db, user: UserId) -> Result<Preferences, ShellError> {
    let cx = Ctx::system("shell.preferences", std::sync::Arc::new(SystemClock));
    let mut tx = Tx::begin(db, SCHEMA, &cx).await.map_err(internal)?;
    let prefs = read_in(&mut tx, user).await?;
    tx.rollback().await.map_err(internal)?;
    Ok(prefs)
}

/// What the digest sweep needs of a person's preferences.
#[derive(Debug, Clone)]
pub(crate) struct DigestPrefs {
    pub time_zone: Option<String>,
    pub working_days: Vec<u8>,
    pub digest_time: String,
}

impl Default for DigestPrefs {
    fn default() -> Self {
        let defaults = Preferences::defaults();
        Self {
            time_zone: defaults.time_zone,
            working_days: defaults.working_days,
            digest_time: defaults.digest_time,
        }
    }
}

/// The digest preferences of `users` in one statement; a user without a row is absent from the
/// map (the caller uses [`DigestPrefs::default`]).
pub(crate) async fn digest_prefs_of(
    tx: &mut Tx,
    users: &[uuid::Uuid],
) -> Result<std::collections::HashMap<uuid::Uuid, DigestPrefs>, ShellError> {
    let rows: Vec<(uuid::Uuid, Option<String>, Vec<i64>, String)> = sqlx::query_as(
        "SELECT user_id, time_zone, working_days, to_char(digest_time, 'HH24:MI') \
         FROM shell.user_pref WHERE user_id = ANY($1)",
    )
    .bind(users.to_vec())
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    Ok(rows
        .into_iter()
        .map(|(user, time_zone, days, digest_time)| {
            (
                user,
                DigestPrefs {
                    time_zone,
                    working_days: days
                        .into_iter()
                        .filter_map(|d| u8::try_from(d).ok())
                        .collect(),
                    digest_time,
                },
            )
        })
        .collect())
}

/// The caller's preferences.
pub(crate) async fn get(deps: &ShellDeps, cx: &Ctx) -> Result<Preferences, ShellError> {
    require_personal(cx, Level::Read)?;
    preferences_for(&deps.db, cx.actor().user_id()).await
}

/// Applies a merge patch to the caller's preferences.
pub(crate) async fn update(
    deps: &ShellDeps,
    cx: &Ctx,
    patch: PreferencesPatch,
    expected: Option<Version>,
) -> Result<Preferences, PrefsError> {
    require_personal(cx, Level::Write)?;
    let checked = check(&patch, &deps.registry).map_err(PrefsError::Fields)?;
    let user = cx.actor().user_id();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)?;
    if patch.is_empty() {
        let prefs = read_in(&mut tx, user).await?;
        tx.rollback().await.map_err(internal)?;
        return if expected.is_some_and(|v| v.get() != prefs.version) {
            Err(ShellError::VersionConflict.into())
        } else {
            Ok(prefs)
        };
    }
    sqlx::query("INSERT INTO shell.user_pref (user_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(user.as_uuid())
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    let row: Row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS} FROM shell.user_pref WHERE user_id = $1 FOR UPDATE"
    )))
    .bind(user.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    if expected.is_some_and(|v| v != row.version) {
        return Err(ShellError::VersionConflict.into());
    }
    let theme = checked
        .theme
        .map_or(row.theme.clone(), |t| t.as_str().to_owned());
    let single_key = patch
        .single_key_shortcuts
        .unwrap_or(row.single_key_shortcuts);
    let time_zone = patch.time_zone.clone().unwrap_or(row.time_zone.clone());
    let working_days = checked
        .working_days
        .unwrap_or_else(|| row.working_days.clone());
    let digest_time = patch
        .digest_time
        .clone()
        .unwrap_or_else(|| row.digest_time.clone());
    let quiet_hours = match &patch.quiet_hours {
        Some(q) => q
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(internal)?,
        None => row.quiet_hours.clone(),
    };
    let recent_refs = patch
        .recent_refs
        .clone()
        .unwrap_or_else(|| row.recent_refs.clone());
    sqlx::query(
        "UPDATE shell.user_pref SET theme = $2, single_key_shortcuts = $3, time_zone = $4, \
         working_days = $5, digest_time = $6::text::time, quiet_hours = $7, recent_refs = $8, \
         version = version + 1, updated_at = $9 WHERE user_id = $1",
    )
    .bind(user.as_uuid())
    .bind(theme)
    .bind(single_key)
    .bind(time_zone)
    .bind(working_days)
    .bind(digest_time)
    .bind(quiet_hours)
    .bind(recent_refs)
    .bind(cx.now())
    .execute(&mut *tx)
    .await
    .map_err(internal)?;
    for (key, channel, enabled) in &checked.notifications {
        // In-app is always on; a stored `true` would say nothing.
        match (channel, enabled) {
            (Channel::InApp, _) => {}
            (_, Some(on)) => {
                sqlx::query(
                    "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (user_id, type_or_class, channel) DO UPDATE SET enabled = EXCLUDED.enabled",
                )
                .bind(user.as_uuid())
                .bind(key)
                .bind(channel.as_str())
                .bind(on)
                .execute(&mut *tx)
                .await
                .map_err(internal)?;
            }
            (_, None) => {
                sqlx::query(
                    "DELETE FROM shell.notification_pref \
                     WHERE user_id = $1 AND type_or_class = $2 AND channel = $3",
                )
                .bind(user.as_uuid())
                .bind(key)
                .bind(channel.as_str())
                .execute(&mut *tx)
                .await
                .map_err(internal)?;
            }
        }
    }
    let prefs = read_in(&mut tx, user).await?;
    tx.commit().await.map_err(internal)?;
    deps.zone_cache.evict(user);
    Ok(prefs)
}
