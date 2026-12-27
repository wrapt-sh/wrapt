//! The local owner's own profile (local-profile-edit plan D2 to D4): their display name and time
//! zone, edited in local mode only. Outside local mode names come from the sign-in provider, so
//! the write is refused; there is no user id in the request, so another person's profile is
//! unreachable by construction.

use sqlx::query;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::Tx;

use crate::events::IdentityEvent;
use crate::setup::lock_local_mode;
use crate::{Identity, IdentityError, Me, SCHEMA};

/// The longest display name, in characters.
const NAME_MAX: usize = 100;
/// The longest time zone name, in bytes.
const ZONE_MAX: usize = 64;

/// A change to the caller's profile. An absent member keeps its value; `Some(None)` is a `null`
/// in the request, which neither member accepts.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProfilePatch<'a> {
    /// The new display name.
    pub display_name: Option<Option<&'a str>>,
    /// The new IANA time zone name.
    pub timezone: Option<Option<&'a str>>,
}

/// The trimmed display name, 1 to 100 characters without control characters.
fn clean_display_name(name: Option<&str>) -> Result<String, IdentityError> {
    let name = name.map(str::trim).unwrap_or_default();
    if name.is_empty() || name.chars().count() > NAME_MAX || name.chars().any(char::is_control) {
        return Err(IdentityError::Invalid("invalid_name"));
    }
    Ok(name.to_owned())
}

/// The canonical IANA name of `zone`, looked up in the bundled database so the answer does not
/// depend on the host's zoneinfo.
fn canonical_zone(zone: Option<&str>) -> Result<String, IdentityError> {
    let invalid = || IdentityError::Invalid("invalid_timezone");
    let zone = zone.ok_or_else(invalid)?;
    if zone.is_empty() || zone.len() > ZONE_MAX {
        return Err(invalid());
    }
    let tz = jiff::tz::TimeZoneDatabase::bundled()
        .get(zone)
        .map_err(|_| invalid())?;
    match tz.iana_name() {
        Some(name) if name != "Etc/Unknown" => Ok(name.to_owned()),
        _ => Err(invalid()),
    }
}

impl Identity {
    /// Saves the caller's display name and/or time zone (D2 to D4), in the order: a browser
    /// session only; the caller must be the local owner (a cheap read first, so a refused call
    /// opens no transaction); the values are valid; an empty patch answers without writing;
    /// then one transaction that locks `identity.instance` `FOR UPDATE`, rechecks local mode,
    /// updates the row and records `ProfileChanged` (field names only).
    ///
    /// # Errors
    /// [`IdentityError::Forbidden`] for a token, a service account or a ticket;
    /// [`IdentityError::Conflict`] (`profile_managed`) for anyone but the local owner or outside
    /// local mode; [`IdentityError::Invalid`] (`invalid_name`, `invalid_timezone`); a database
    /// failure.
    #[tracing::instrument(skip_all)]
    pub async fn update_local_profile(
        &self,
        cx: &Ctx,
        patch: ProfilePatch<'_>,
    ) -> Result<Me, IdentityError> {
        if cx.principal().kind != PrincipalKind::Session {
            return Err(IdentityError::Forbidden(
                "the profile is edited from a browser session",
            ));
        }
        let caller = cx.principal().user_id;
        if self.instance().local_mode().await? != Some(caller) {
            return Err(IdentityError::Conflict("profile_managed"));
        }
        let name = patch.display_name.map(clean_display_name).transpose()?;
        let zone = patch.timezone.map(canonical_zone).transpose()?;
        let mut fields: Vec<&'static str> = Vec::new();
        if name.is_some() {
            fields.push("display_name");
        }
        if zone.is_some() {
            fields.push("timezone");
        }
        if fields.is_empty() {
            return self.me(cx).await;
        }

        let system = self.system_cx();
        let now = system.now();
        let mut tx = Tx::begin(self.db(), SCHEMA, &system).await?;
        if lock_local_mode(&mut tx).await? != Some(caller) {
            tx.rollback().await?;
            return Err(IdentityError::Conflict("profile_managed"));
        }
        query(
            "UPDATE identity.\"user\" SET display_name = COALESCE($2, display_name), \
             timezone = COALESCE($3, timezone), updated_at = $4 WHERE id = $1",
        )
        .bind(caller.as_uuid())
        .bind(name.as_deref())
        .bind(zone.as_deref())
        .bind(now)
        .execute(&mut *tx)
        .await?;
        self.sink()
            .record(
                &mut tx,
                IdentityEvent::ProfileChanged {
                    user_id: caller,
                    fields,
                },
            )
            .await?;
        tx.commit().await?;
        self.evict_user(caller);
        self.me(cx).await
    }
}
