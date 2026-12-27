//! The identity resolver (plan D9): completes a subject's identifiers from the user directory.

use std::collections::BTreeSet;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_identity::{Identity, IdentityError, User};
use wrapt_privacy_api::{PrivacyError, SubjectIdentifiers, SubjectResolver, redactor};

/// The display name of a pseudonymized user; never a needle.
const FORMER: &str = "Former member";

/// Adds, for every email, user id or handle that names a user, that user's id, email, display
/// name and handle. Never removes what the admin entered and refuses nothing.
pub(crate) struct IdentityResolver {
    identity: Identity,
}

impl IdentityResolver {
    pub(crate) fn new(identity: Identity) -> Self {
        Self { identity }
    }
}

fn unavailable(e: &IdentityError) -> PrivacyError {
    PrivacyError::Unavailable(e.to_string())
}

fn push(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v.eq_ignore_ascii_case(value)) {
        list.push(value.to_owned());
    }
}

fn add(s: &mut SubjectIdentifiers, user: &User) {
    if !s.user_ids.contains(&user.id.as_uuid()) {
        s.user_ids.push(user.id.as_uuid());
    }
    // A pseudonymized account holds no identifier worth matching (its name would redact every
    // "Former member" in the company's text).
    if user.email.ends_with("@erased.invalid") || user.display_name == FORMER {
        return;
    }
    push(&mut s.emails, &user.email);
    push(&mut s.handles, &user.handle);
    // A name the redactor would refuse is left out: the resolver refuses nothing.
    if user.display_name.trim().chars().count() >= redactor::MIN_NAME_CHARS
        && !s
            .names
            .iter()
            .any(|n| n.eq_ignore_ascii_case(&user.display_name))
    {
        s.names.push(user.display_name.trim().to_owned());
    }
}

#[async_trait]
impl SubjectResolver for IdentityResolver {
    async fn resolve(&self, _cx: &Ctx, s: &mut SubjectIdentifiers) -> Result<(), PrivacyError> {
        let mut found: Vec<User> = Vec::new();
        let mut seen: BTreeSet<UserId> = BTreeSet::new();
        let mut take = |user: Option<User>| {
            if let Some(u) = user
                && seen.insert(u.id)
            {
                found.push(u);
            }
        };
        for email in s.emails.clone() {
            take(
                self.identity
                    .user_by_email(&email)
                    .await
                    .map_err(|e| unavailable(&e))?,
            );
        }
        for id in s.user_ids.clone() {
            take(
                self.identity
                    .user(UserId::from_uuid(id))
                    .await
                    .map_err(|e| unavailable(&e))?,
            );
        }
        let handles = s.handles.clone();
        if !handles.is_empty() {
            let refs: Vec<&str> = handles.iter().map(String::as_str).collect();
            let by_handle = self
                .identity
                .users_by_handle(&refs)
                .await
                .map_err(|e| unavailable(&e))?;
            for id in by_handle.values() {
                take(self.identity.user(*id).await.map_err(|e| unavailable(&e))?);
            }
        }
        for user in &found {
            add(s, user);
        }
        Ok(())
    }
}
