//! Committed fixture people (plan real-sign-in-tests): `fixtures/people.json` at the repository
//! root lists fictional people with a test password each. [`Identity::load_fixture_people`]
//! creates them and gives each a password credential, so tests and development databases sign in
//! the way a person does. It refuses to run outside the `development` and `test` environments.

use std::sync::LazyLock;

use serde::Deserialize;
use sqlx::query;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_db::Tx;

use crate::model::SeedUser;
use crate::{Identity, IdentityError, SCHEMA};

/// The environment names in which fixtures may be loaded.
const ALLOWED_ENVIRONMENTS: [&str; 2] = ["development", "test"];

/// One fixture person, as `fixtures/people.json` lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixturePerson {
    /// The id.
    pub id: UserId,
    /// The email (lowercase, an `.example` domain).
    pub email: String,
    /// The handle with its leading `@`, such as `@maya` (the file stores it without).
    pub handle: String,
    /// The display name.
    pub display_name: String,
    /// The role.
    pub role: Role,
    /// The committed test password (never a real credential).
    pub password: String,
}

impl FixturePerson {
    /// The person as a [`SeedUser`].
    #[must_use]
    pub fn seed(&self) -> SeedUser<'_> {
        SeedUser {
            id: self.id,
            email: &self.email,
            handle: &self.handle,
            display_name: &self.display_name,
            role: self.role,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPerson {
    id: Uuid,
    email: String,
    handle: String,
    name: String,
    role: String,
    password: String,
}

/// Parses the text of a fixture file (a JSON array of people).
///
/// # Errors
/// A message when the text is not valid fixture JSON.
pub fn parse_fixture_people(text: &str) -> Result<Vec<FixturePerson>, String> {
    let raw: Vec<RawPerson> = serde_json::from_str(text).map_err(|e| e.to_string())?;
    raw.into_iter()
        .map(|p| {
            let role = p.role.parse::<Role>().map_err(|e| e.to_string())?;
            Ok(FixturePerson {
                id: UserId::from_uuid(p.id),
                email: p.email,
                handle: format!("@{}", p.handle.trim_start_matches('@')),
                display_name: p.name,
                role,
                password: p.password,
            })
        })
        .collect()
}

/// The people of `fixtures/people.json`, parsed once. Index it (`FIXTURE_PEOPLE[0]` is Maya Lind,
/// the admin; `[1]` is Tom Becker, a member) or pass `&FIXTURE_PEOPLE` to
/// [`Identity::load_fixture_people`].
#[allow(clippy::expect_used)] // the file is committed and tested; a bad edit fails every test
pub static FIXTURE_PEOPLE: LazyLock<Vec<FixturePerson>> = LazyLock::new(|| {
    parse_fixture_people(include_str!("../../../../fixtures/people.json"))
        .expect("fixtures/people.json is valid")
});

impl Identity {
    /// Loads fixture people: creates or updates them as [`Identity::seed_users`] does (a seeded
    /// admin completes a pending instance) and writes each a password credential, hashed with the
    /// service's own hasher. Idempotent: a person who exists is brought to the fixture, and the
    /// password is set again.
    ///
    /// # Errors
    /// [`IdentityError::FixturesRefused`] unless the environment is `development` or `test`;
    /// otherwise as [`Identity::seed_users`].
    #[tracing::instrument(skip_all, fields(count = people.len()))]
    pub async fn load_fixture_people(&self, people: &[FixturePerson]) -> Result<(), IdentityError> {
        if !ALLOWED_ENVIRONMENTS.contains(&self.env_name()) {
            return Err(IdentityError::FixturesRefused);
        }
        let seeds: Vec<SeedUser<'_>> = people.iter().map(FixturePerson::seed).collect();
        self.seed_users(&seeds).await?;
        let cx = self.system_cx();
        let now = cx.now();
        let mut hashes = Vec::with_capacity(people.len());
        for person in people {
            hashes.push(self.password_hasher().hash(&person.password).await?);
        }
        let mut tx = Tx::begin(self.db(), SCHEMA, &cx).await?;
        for (person, hash) in people.iter().zip(&hashes) {
            query(
                "INSERT INTO identity.credential (user_id, kind, hash, version, created_at) \
                 VALUES ($1, 'password', $2, 1, $3) \
                 ON CONFLICT (user_id, kind) DO UPDATE \
                 SET hash = EXCLUDED.hash, version = identity.credential.version + 1, \
                     created_at = EXCLUDED.created_at",
            )
            .bind(person.id.as_uuid())
            .bind(hash)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        for person in people {
            self.evict_user(person.id);
        }
        Ok(())
    }
}
