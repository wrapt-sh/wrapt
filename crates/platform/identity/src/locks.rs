//! The identity mutex: the system user's row, locked `FOR NO KEY UPDATE`, serialises rare identity
//! writes whose invariants a unique index cannot express (the last active admin must stay; a new
//! user's handle must be free). `FOR NO KEY UPDATE` conflicts with itself but not with the
//! `FOR KEY SHARE` lock that foreign-key checks take on the referenced row, so rows that
//! reference the system user (`created_by`, `granted_by`, ...) are never held up by it.

use sqlx::query_scalar;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_db::Tx;

use crate::IdentityError;

/// Takes the identity mutex until the transaction ends.
pub(crate) async fn lock(tx: &mut Tx) -> Result<(), IdentityError> {
    query_scalar!(
        r#"SELECT id FROM identity."user" WHERE id = $1 AND is_system FOR NO KEY UPDATE"#,
        SYSTEM_USER_ID.as_uuid()
    )
    .fetch_one(&mut **tx)
    .await?;
    Ok(())
}
