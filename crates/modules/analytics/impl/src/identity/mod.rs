//! Identity resolution (ADR-0062, plan DT3 D20, D23): the Postgres identity graph, the identity
//! job that fills it from ClickHouse events and pushes it back, `IdentityService::expand_subject`
//! and the erasure guard the job and `erase` share.
//!
//! * [`rules`]: the merge rules as a pure state machine (rules 1 to 3 and 5 to 7);
//! * [`job`]: `analytics.identity`, every minute;
//! * [`push`]: the ClickHouse rows of a committed batch, in claimed windows ([`push_claim`]);
//! * [`touch`]: `persons.first_touch_*` and `persons.last_touch_*` from the person's sessions;
//! * [`activity`]: the daily `last_seen_at` step.
//!
//! **The erasure guard.** An erasure writes tombstones (`analytics.erasure_tombstone`:
//! the SHA-256 of the normalised identifier) and deletes the identity rows in one transaction
//! that first takes [`lock_namespaces`] for every namespace of the expanded subject. The identity
//! job takes the same locks, for the namespaces of its batch, and checks the tombstones under the
//! lock ([`tombstoned_among`]). Whichever transaction gets the lock first wins: an upsert that
//! ran before the erasure is erased with the rest; one that runs after sees the tombstone and
//! creates nothing.

pub mod activity;
pub mod events;
pub mod job;
pub mod push;
pub(crate) mod push_claim;
pub mod rules;
pub mod touch;

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use sqlx::Row;
use sqlx::postgres::PgConnection;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, ExpandedSubject, IdentityService, SubjectIdentifiers};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_authz::require_admin;
use wrapt_core::{Ctx, Timestamp};

pub use job::{
    IDENTITY_KIND, IdentityDeps, IdentityReport, identity_job, identity_schedule, run_identity,
};

use crate::SCHEMA;
use crate::service::{Service, unavailable};

/// What a tombstone identifies (`analytics.erasure_tombstone.kind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TombstoneKind {
    /// A product user id, in a namespace.
    UserId,
    /// An anonymous (cookie) id, in a namespace.
    AnonymousId,
    /// An email address; the namespace is empty.
    Email,
    /// A person id (UUID), in the namespace of the person.
    PersonId,
}

impl TombstoneKind {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserId => "user_id",
            Self::AnonymousId => "anonymous_id",
            Self::Email => "email",
            Self::PersonId => "person_id",
        }
    }
}

/// The normalised form that is hashed: emails are trimmed and lower-cased, person ids are the
/// lower-case hyphenated UUID, everything else is verbatim.
#[must_use]
pub fn normalise_identifier(kind: TombstoneKind, id: &str) -> String {
    match kind {
        TombstoneKind::Email => normalise_email(id),
        TombstoneKind::PersonId => Uuid::parse_str(id.trim())
            .map_or_else(|_| id.trim().to_lowercase(), |u| u.hyphenated().to_string()),
        TombstoneKind::UserId | TombstoneKind::AnonymousId => id.to_owned(),
    }
}

/// An email address normalised for matching and hashing: the canonical form of
/// `wrapt_analytics_api::canonical_email` (trimmed, lower-cased, domain in ASCII). Text that is
/// not a valid email is only trimmed and lower-cased.
#[must_use]
pub fn normalise_email(email: &str) -> String {
    wrapt_analytics_api::canonical_email(email).unwrap_or_else(|| email.trim().to_lowercase())
}

/// The `id_hash` of a tombstone: SHA-256 of the normalised identifier. For an email it equals the
/// hash inside the email-only user id `email:<hex>` (ADR-0062 rule 6).
#[must_use]
pub fn id_hash(kind: TombstoneKind, id: &str) -> [u8; 32] {
    Sha256::digest(normalise_identifier(kind, id).as_bytes()).into()
}

/// Lower-case hexadecimal.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// The email-only user id of an email (ADR-0062 rule 6): `email:` and the SHA-256 of the
/// normalised address.
#[must_use]
pub fn email_user_id(email: &str) -> String {
    format!("email:{}", hex(&id_hash(TombstoneKind::Email, email)))
}

/// The `bigint` advisory-lock key of an identity namespace: the first eight bytes of
/// SHA-256 of `harness/analytics/identity/<namespace>`. The identity job and `erase` take the
/// same key through [`lock_namespaces`].
#[must_use]
pub fn lock_key(namespace: &str) -> i64 {
    let digest = Sha256::digest(format!("harness/analytics/identity/{namespace}").as_bytes());
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(first)
}

/// Takes the transaction-scoped advisory lock of each namespace, in sorted order (so two
/// transactions locking several namespaces cannot deadlock). Held until the transaction ends.
///
/// # Errors
/// A database error.
pub async fn lock_namespaces<'a>(
    conn: &mut PgConnection,
    namespaces: impl IntoIterator<Item = &'a str>,
) -> Result<(), sqlx::Error> {
    let sorted: BTreeSet<&str> = namespaces.into_iter().collect();
    for namespace in sorted {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(lock_key(namespace))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// One identifier to look up: the kind, the namespace (`""` for emails) and the hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Candidate {
    /// What the identifier is.
    pub kind: TombstoneKind,
    /// The identity namespace; empty for an email.
    pub namespace: String,
    /// SHA-256 of the normalised identifier ([`id_hash`]).
    pub hash: [u8; 32],
}

impl Candidate {
    /// The candidate for `id` of `kind` in `namespace` (ignored for emails).
    #[must_use]
    pub fn new(kind: TombstoneKind, namespace: &str, id: &str) -> Self {
        Self {
            kind,
            namespace: if kind == TombstoneKind::Email {
                String::new()
            } else {
                namespace.to_owned()
            },
            hash: id_hash(kind, id),
        }
    }

    /// The email candidate of the hash inside an email-only user id (`email:<hex>`); `None` when
    /// `user_id` is not one.
    #[must_use]
    pub fn email_of_user_id(user_id: &str) -> Option<Self> {
        let hex = user_id.strip_prefix("email:")?;
        let mut hash = [0u8; 32];
        if hex.len() != 64 {
            return None;
        }
        for (i, slot) in hash.iter_mut().enumerate() {
            *slot = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
        }
        Some(Self {
            kind: TombstoneKind::Email,
            namespace: String::new(),
            hash,
        })
    }
}

/// The candidates that stop a person row: its user id, its person id and, for an email-only user
/// id, the email hash.
#[must_use]
pub fn user_candidates(namespace: &str, user_id: &str) -> Vec<Candidate> {
    let mut out = vec![
        Candidate::new(TombstoneKind::UserId, namespace, user_id),
        Candidate::new(
            TombstoneKind::PersonId,
            namespace,
            &person_id_for_user(namespace, user_id).to_string(),
        ),
    ];
    out.extend(Candidate::email_of_user_id(user_id));
    out
}

/// The candidates that stop an anonymous id: the id and its person id.
#[must_use]
pub fn anonymous_candidates(namespace: &str, anonymous_id: &str) -> Vec<Candidate> {
    vec![
        Candidate::new(TombstoneKind::AnonymousId, namespace, anonymous_id),
        Candidate::new(
            TombstoneKind::PersonId,
            namespace,
            &person_id_for_anonymous(namespace, anonymous_id).to_string(),
        ),
    ]
}

/// Of `candidates`, those with a tombstone. Call it inside the transaction that holds
/// [`lock_namespaces`], so the answer cannot be overtaken by an erasure.
///
/// # Errors
/// A database error.
pub async fn tombstoned_among(
    conn: &mut PgConnection,
    candidates: &[Candidate],
) -> Result<HashSet<Candidate>, sqlx::Error> {
    if candidates.is_empty() {
        return Ok(HashSet::new());
    }
    let kinds: Vec<&str> = candidates.iter().map(|c| c.kind.as_str()).collect();
    let namespaces: Vec<&str> = candidates.iter().map(|c| c.namespace.as_str()).collect();
    let hashes: Vec<Vec<u8>> = candidates.iter().map(|c| c.hash.to_vec()).collect();
    let rows = sqlx::query(
        "SELECT t.kind, t.namespace, t.id_hash FROM analytics.erasure_tombstone t
          WHERE (t.kind, t.namespace, t.id_hash) IN (
                SELECT * FROM unnest($1::text[], $2::text[], $3::bytea[]))",
    )
    .bind(&kinds)
    .bind(&namespaces)
    .bind(&hashes)
    .fetch_all(&mut *conn)
    .await?;
    let found: HashSet<(String, String, Vec<u8>)> = rows
        .iter()
        .filter_map(|r| {
            Some((
                r.try_get("kind").ok()?,
                r.try_get("namespace").ok()?,
                r.try_get("id_hash").ok()?,
            ))
        })
        .collect();
    Ok(candidates
        .iter()
        .filter(|c| {
            found.contains(&(
                c.kind.as_str().to_owned(),
                c.namespace.clone(),
                c.hash.to_vec(),
            ))
        })
        .cloned()
        .collect())
}

/// Records a tombstone (idempotent). For `erase`; the caller holds [`lock_namespaces`].
///
/// # Errors
/// A database error.
pub async fn insert_tombstone(
    conn: &mut PgConnection,
    kind: TombstoneKind,
    namespace: &str,
    id: &str,
    erased_at: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO analytics.erasure_tombstone (kind, namespace, id_hash, erased_at)
         VALUES ($1, $2, $3, $4) ON CONFLICT (kind, namespace, id_hash) DO NOTHING",
    )
    .bind(kind.as_str())
    .bind(namespace)
    .bind(id_hash(kind, id).to_vec())
    .bind(erased_at)
    .execute(conn)
    .await?;
    Ok(())
}

// -- expand_subject ----------------------------------------------------------------------------

#[derive(Default)]
struct Walk {
    users: BTreeMap<String, BTreeSet<String>>,
    anons: BTreeMap<String, BTreeSet<String>>,
    emails: BTreeSet<String>,
    persons: BTreeSet<Uuid>,
    user_queue: VecDeque<(String, String)>,
    anon_queue: VecDeque<(String, String)>,
    email_queue: VecDeque<String>,
}

impl Walk {
    fn add_user(&mut self, ns: &str, user_id: &str) {
        if self
            .users
            .entry(ns.to_owned())
            .or_default()
            .insert(user_id.to_owned())
        {
            self.persons.insert(person_id_for_user(ns, user_id));
            self.user_queue
                .push_back((ns.to_owned(), user_id.to_owned()));
        }
    }

    fn add_anon(&mut self, ns: &str, anon: &str) {
        if self
            .anons
            .entry(ns.to_owned())
            .or_default()
            .insert(anon.to_owned())
        {
            self.persons.insert(person_id_for_anonymous(ns, anon));
            self.anon_queue.push_back((ns.to_owned(), anon.to_owned()));
        }
    }

    fn add_email(&mut self, email: &str) {
        let email = normalise_email(email);
        if !email.is_empty() && self.emails.insert(email.clone()) {
            self.email_queue.push_back(email);
        }
    }
}

impl Service {
    pub(crate) async fn walk(
        &self,
        conn: &mut PgConnection,
        subject: &SubjectIdentifiers,
    ) -> Result<ExpandedSubject, AnalyticsError> {
        let property_ns: Vec<String> =
            sqlx::query_scalar("SELECT DISTINCT namespace FROM analytics.property")
                .fetch_all(&mut *conn)
                .await
                .map_err(unavailable)?;
        let mut walk = Walk::default();
        for email in &subject.emails {
            walk.add_email(email);
        }
        for (ns, ids) in &subject.user_ids {
            for id in ids {
                walk.add_user(ns, id);
            }
        }
        for (ns, ids) in &subject.anonymous_ids {
            for id in ids {
                walk.add_anon(ns, id);
            }
        }
        loop {
            if let Some(email) = walk.email_queue.pop_front() {
                // The email-only user id exists in every namespace that has a property or a person.
                let namespaces: BTreeSet<String> = property_ns
                    .iter()
                    .cloned()
                    .chain(walk.users.keys().cloned())
                    .chain(walk.anons.keys().cloned())
                    .collect();
                for ns in &namespaces {
                    walk.add_user(ns, &email_user_id(&email));
                }
                let rows =
                    sqlx::query("SELECT namespace, user_id FROM analytics.person WHERE email = $1")
                        .bind(&email)
                        .fetch_all(&mut *conn)
                        .await
                        .map_err(unavailable)?;
                for row in rows {
                    let ns: String = row.try_get("namespace").map_err(unavailable)?;
                    let user: String = row.try_get("user_id").map_err(unavailable)?;
                    walk.add_user(&ns, &user);
                }
            } else if let Some((ns, user)) = walk.user_queue.pop_front() {
                let pid = person_id_for_user(&ns, &user);
                if let Some(row) = sqlx::query(
                    "SELECT email, merged_into FROM analytics.person WHERE namespace = $1 AND user_id = $2",
                )
                .bind(&ns)
                .bind(&user)
                .fetch_optional(&mut *conn)
                .await
                .map_err(unavailable)?
                {
                    let email: Option<String> = row.try_get("email").map_err(unavailable)?;
                    if let Some(email) = email {
                        walk.add_email(&email);
                    }
                    // An email-only person merged into a user (rule 6): the email's owner is
                    // that user.
                    let merged_into: Option<Uuid> =
                        row.try_get("merged_into").map_err(unavailable)?;
                    if let (true, Some(target)) = (user.starts_with("email:"), merged_into) {
                        let target_user: Option<String> = sqlx::query_scalar(
                            "SELECT user_id FROM analytics.person WHERE namespace = $1 AND person_id = $2",
                        )
                        .bind(&ns)
                        .bind(target)
                        .fetch_optional(&mut *conn)
                        .await
                        .map_err(unavailable)?;
                        if let Some(target_user) = target_user {
                            walk.add_user(&ns, &target_user);
                        }
                    }
                }
                let anons: Vec<String> = sqlx::query_scalar(
                    "SELECT anonymous_id FROM analytics.identity_link
                      WHERE namespace = $1 AND person_id = $2",
                )
                .bind(&ns)
                .bind(pid)
                .fetch_all(&mut *conn)
                .await
                .map_err(unavailable)?;
                for anon in anons {
                    walk.add_anon(&ns, &anon);
                }
                let merged: Vec<String> = sqlx::query_scalar(
                    "SELECT user_id FROM analytics.person WHERE namespace = $1 AND merged_into = $2",
                )
                .bind(&ns)
                .bind(pid)
                .fetch_all(&mut *conn)
                .await
                .map_err(unavailable)?;
                for other in merged {
                    walk.add_user(&ns, &other);
                }
            } else if let Some((ns, anon)) = walk.anon_queue.pop_front() {
                let linked: Option<String> = sqlx::query_scalar(
                    "SELECT p.user_id FROM analytics.identity_link l
                       JOIN analytics.person p ON p.person_id = l.person_id AND p.namespace = l.namespace
                      WHERE l.namespace = $1 AND l.anonymous_id = $2",
                )
                .bind(&ns)
                .bind(&anon)
                .fetch_optional(&mut *conn)
                .await
                .map_err(unavailable)?;
                if let Some(user) = linked {
                    walk.add_user(&ns, &user);
                }
            } else {
                break;
            }
        }
        let namespaces = walk
            .users
            .keys()
            .chain(walk.anons.keys())
            .cloned()
            .collect();
        Ok(ExpandedSubject {
            namespaces,
            user_ids: walk.users,
            anonymous_ids: walk.anons,
            person_ids: walk.persons,
            emails: walk.emails,
        })
    }
}

#[async_trait]
impl IdentityService for Service {
    async fn expand_subject(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
    ) -> Result<ExpandedSubject, AnalyticsError> {
        require_admin(cx.principal()).map_err(|_| AnalyticsError::Forbidden)?;
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        self.walk(&mut tx, subject).await
    }
}
