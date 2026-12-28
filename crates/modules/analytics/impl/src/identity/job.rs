//! `analytics.identity` (plan DT3 D16, D20, ADR-0062): every minute on the `default` queue,
//! skipping a missed or overlapping run, gated by `analytics.enabled`.
//!
//! One run: (1) push what an earlier run committed but could not push ([`push::push_pending`]);
//! (2) read the events inserted since the cursor less a two-minute overlap, deduplicated with
//! `LIMIT 1 BY uuid`: `$identify`, `$alias`, `$groupidentify` and events carrying both
//! `anonymous_id` and `user_id`, skipping bots and the `exempt` and `denied` consent states
//! (ADR-0068 purpose restriction), and the `identify_pii_queue` rows; (3) per chunk, one Postgres
//! transaction that takes the per-namespace erasure locks, drops everything a tombstone covers,
//! applies the rules ([`super::rules`]) and writes the graph; (4) push to ClickHouse; (5) advance
//! the cursor; (6) the daily activity step ([`super::activity`]).
//!
//! The cursor is a ClickHouse `_inserted_at` (the largest seen), never the application clock, so
//! a replay of the overlap window re-reads rows already handled and changes nothing.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_analytics_api::events::{AccountFacts, AccountMemberDomain};
use wrapt_analytics_ingest::ids::person_id_for_user;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_events::Events;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_privacy_api::{IdentifierKind, PrivacyService};

use super::rules::{Change, EMAIL_PREFIX, Graph, LinkState, Observation, PersonState, Resolver};
use super::{
    Candidate, TombstoneKind, anonymous_candidates, events, lock_namespaces, normalise_email, push,
    tombstoned_among, user_candidates,
};
use crate::service::{AnalyticsDeps, unavailable};
use crate::{ENABLED, SCHEMA};

/// The kind of the identity job.
pub const IDENTITY_KIND: &str = "analytics.identity";
const CURSOR_JOB: &str = "analytics.identity";
const OVERLAP_MS: i64 = 2 * 60 * 1000;
const CHUNK: usize = 500;

/// What the identity job needs.
#[derive(Clone)]
pub struct IdentityDeps {
    /// The shared analytics handles.
    pub base: AnalyticsDeps,
    /// The events handle (`product.account.*` are emitted in the identity transaction).
    pub events: Events,
    /// The platform privacy service: re-ingestion checks (ADR-0019). `None` skips that check;
    /// the analytics tombstones are always checked.
    pub privacy: Option<Arc<dyn PrivacyService>>,
    /// `[analytics] email_pepper` (ADR-0082). Unset leaves `email_hmac` empty.
    pub email_pepper: Option<Vec<u8>>,
}

impl std::fmt::Debug for IdentityDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityDeps").finish_non_exhaustive()
    }
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdentityReport {
    /// Link, alias and trait/group rows read.
    pub rows_read: u64,
    /// Persons created.
    pub persons_created: u64,
    /// Links created or replaced.
    pub links_written: u64,
    /// Person merges (rule 6).
    pub merges: u64,
    /// Rule 2 conflicts (anonymous id already linked to another user).
    pub conflicts: u64,
    /// Trait rows applied to persons.
    pub traits_applied: u64,
    /// Accounts created.
    pub accounts_created: u64,
    /// Accounts updated.
    pub accounts_updated: u64,
    /// Rows dropped because a tombstone covers them.
    pub skipped_erased: u64,
    /// What reached ClickHouse.
    pub pushed: push::PushReport,
    /// Days the activity step recorded.
    pub activity_days: u64,
    /// Hand-off records written (`analytics.identification`, DT5c D4).
    pub identifications: u64,
    /// Compacted links revived because their anonymous id sent an event (plan D22).
    pub revived: u64,
}

// -- reading ------------------------------------------------------------------------------------

#[derive(Debug, clickhouse::Row, Deserialize)]
struct LinkEvent {
    namespace: String,
    event: String,
    anonymous_id: String,
    user_id: String,
    first_ms: i64,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct GroupEvent {
    namespace: String,
    user_id: String,
    account_id: String,
    ts_ms: i64,
    props: String,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct TraitEvent {
    namespace: String,
    user_id: String,
    anonymous_id: String,
    traits: String,
    received_ms: i64,
    #[serde(with = "clickhouse::serde::uuid")]
    uuid: Uuid,
    ingested_ms: i64,
    told_ms: i64,
    property: u16,
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct SignupEvent {
    namespace: String,
    user_id: String,
    #[serde(with = "clickhouse::serde::uuid")]
    uuid: Uuid,
    ts_ms: i64,
    ingested_ms: i64,
}

fn ts(ms: i64) -> Timestamp {
    Timestamp::from_jiff(jiff::Timestamp::from_millisecond(ms).unwrap_or_default())
}

/// Trait keys that are personal data and stay in Postgres (ADR-0062, ADR-0068).
const PII_KEYS: &[&str] = &[
    "email",
    "e_mail",
    "name",
    "first_name",
    "last_name",
    "full_name",
    "firstname",
    "lastname",
    "given_name",
    "family_name",
    "phone",
    "phone_number",
    "mobile",
    "address",
    "street",
    "zip",
    "postal_code",
    "birthday",
    "birthdate",
    "dob",
    "ip",
    "ip_address",
];

/// The reserved trait the tracker's forms module adds to a form's identify (ADR-0062 rule 6,
/// DT5c D3): it tells a form submit from a login identify and is never stored.
pub(crate) const FORM_TRAIT: &str = "$hx_form";

/// The reserved trait that carries the answer to "how did you hear about us" (WEB-FR-43, plan
/// CM3a decision 17). It is personal text: kept in the Postgres person traits, read only by
/// callers with `dc:analytics.pii`, and removed from everything that reaches ClickHouse
/// (`rest`, and the person properties the push sends).
pub(crate) const HOW_HEARD_TRAIT: &str = "$hx_how_heard";

/// The longest answer kept, in characters.
const HOW_HEARD_MAX_CHARS: usize = 500;

/// What [`split_traits`] returns.
struct SplitTraits {
    /// The canonical email, when valid.
    email: Option<String>,
    /// The name.
    name: Option<String>,
    /// The `$hx_form` marker (the form's id, name or `"1"`), removed from `rest`.
    form: Option<String>,
    /// The `$hx_how_heard` answer (trimmed, at most 500 characters), removed from `rest`.
    how_heard: Option<String>,
    /// The traits that may reach ClickHouse.
    rest: Map<String, Value>,
}

/// Splits traits into the personal data that stays in Postgres and the rest that may reach
/// ClickHouse. A string value that looks like personal data is dropped from `rest` whatever its
/// key; the reserved `$hx_form` is returned and removed.
fn split_traits(traits: &Map<String, Value>) -> SplitTraits {
    let text = |k: &str| {
        traits
            .get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let email = text("email")
        .map(|e| normalise_email(&e))
        .filter(|e| valid_email(e));
    let name = text("name").or_else(|| {
        let joined = [text("first_name"), text("last_name")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ");
        (!joined.is_empty()).then_some(joined)
    });
    let form = text(FORM_TRAIT);
    let how_heard = text(HOW_HEARD_TRAIT).map(|t| t.chars().take(HOW_HEARD_MAX_CHARS).collect());
    let mut rest = sanitise_object(traits);
    rest.remove(FORM_TRAIT);
    rest.remove(HOW_HEARD_TRAIT);
    SplitTraits {
        email,
        name,
        form,
        how_heard,
        rest,
    }
}

/// The object less personal keys and detector-matched strings, at any depth.
fn sanitise_object(map: &Map<String, Value>) -> Map<String, Value> {
    map.iter()
        .filter(|(k, _)| !PII_KEYS.contains(&k.to_ascii_lowercase().as_str()))
        .filter_map(|(k, v)| sanitise_value(v).map(|v| (k.clone(), v)))
        .collect()
}

/// `None` drops a string that looks like personal data; containers are cleaned inside.
fn sanitise_value(value: &Value) -> Option<Value> {
    match value {
        Value::String(s) if !wrapt_analytics_ingest::pii::redact(s).1.is_empty() => None,
        Value::Object(map) => Some(Value::Object(sanitise_object(map))),
        Value::Array(items) => Some(Value::Array(
            items.iter().filter_map(sanitise_value).collect(),
        )),
        other => Some(other.clone()),
    }
}

fn valid_email(email: &str) -> bool {
    email.len() <= 320
        && email
            .rsplit_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.'))
}

fn email_domain(email: &str) -> Option<String> {
    email.rsplit_once('@').map(|(_, d)| d.to_owned())
}

// -- work items ---------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct TraitItem {
    namespace: String,
    user_id: String,
    anonymous_id: String,
    email: Option<String>,
    name: Option<String>,
    rest: Map<String, Value>,
    received_ms: i64,
    /// The `$identify` event and the time ClickHouse inserted it (hand-off records, DT5c D4).
    event_uuid: Uuid,
    ingested_ms: i64,
    /// When the event happened, and the property it came from: 0 while the event is not there.
    told_ms: i64,
    property: i16,
    /// `$hx_form` was present with a valid email: a form hand-off.
    form: bool,
    /// The `$hx_how_heard` answer, stored in the Postgres traits only.
    how_heard: Option<String>,
}

/// A `signup_completed` event with a user id (WEB-FR-43).
#[derive(Debug, Clone)]
struct SignupItem {
    namespace: String,
    user_id: String,
    event_uuid: Uuid,
    at_ms: i64,
    ingested_ms: i64,
}

#[derive(Debug, Clone)]
struct GroupItem {
    namespace: String,
    account_id: String,
    user_id: String,
    name: Option<String>,
    rest: Map<String, Value>,
    is_admin: Option<bool>,
    at_ms: i64,
}

#[derive(Debug, Clone)]
enum Work {
    Trait(TraitItem),
    Signup(SignupItem),
    Obs(Observation),
    Group(GroupItem),
}

impl Work {
    fn namespace(&self) -> &str {
        match self {
            Self::Trait(t) => &t.namespace,
            Self::Signup(g) => &g.namespace,
            Self::Obs(o) => o.namespace(),
            Self::Group(g) => &g.namespace,
        }
    }

    /// Everything a tombstone could cover (analytics tombstones).
    fn candidates(&self) -> Vec<Candidate> {
        match self {
            Self::Trait(t) => {
                let mut out = user_candidates(&t.namespace, &t.user_id);
                if !t.anonymous_id.is_empty() {
                    out.extend(anonymous_candidates(&t.namespace, &t.anonymous_id));
                }
                if let Some(email) = &t.email {
                    out.push(Candidate::new(TombstoneKind::Email, "", email));
                }
                out
            }
            Self::Obs(Observation::Person {
                namespace, user_id, ..
            }) => user_candidates(namespace, user_id),
            Self::Obs(Observation::Identify {
                namespace,
                anonymous_id,
                user_id,
                ..
            }) => {
                let mut out = user_candidates(namespace, user_id);
                out.extend(anonymous_candidates(namespace, anonymous_id));
                out
            }
            Self::Obs(Observation::Alias {
                namespace,
                previous_id,
                user_id,
                ..
            }) => {
                let mut out = user_candidates(namespace, user_id);
                if previous_id.starts_with(EMAIL_PREFIX) {
                    out.extend(user_candidates(namespace, previous_id));
                } else {
                    out.extend(anonymous_candidates(namespace, previous_id));
                }
                out
            }
            Self::Signup(g) => user_candidates(&g.namespace, &g.user_id),
            Self::Group(g) => {
                if g.user_id.is_empty() {
                    Vec::new()
                } else {
                    user_candidates(&g.namespace, &g.user_id)
                }
            }
        }
    }

    /// The identifiers the platform privacy service checks (ADR-0019): emails, anonymous ids and
    /// user ids that are Wrapt user ids (C15 `erase` maps those to analytics user ids in every
    /// namespace, so the guard is symmetric).
    fn privacy_identifiers(&self) -> Vec<(IdentifierKind, String)> {
        let mut out = Vec::new();
        match self {
            Self::Trait(t) => {
                if !t.anonymous_id.is_empty() {
                    out.push((IdentifierKind::VisitorId, t.anonymous_id.clone()));
                }
                if let Some(email) = &t.email {
                    out.push((IdentifierKind::Email, email.clone()));
                }
                out.extend(platform_user_id(&t.user_id));
            }
            Self::Obs(Observation::Identify {
                anonymous_id,
                user_id,
                ..
            }) => {
                out.push((IdentifierKind::VisitorId, anonymous_id.clone()));
                out.extend(platform_user_id(user_id));
            }
            Self::Obs(Observation::Alias {
                previous_id,
                user_id,
                ..
            }) => {
                if !previous_id.starts_with(EMAIL_PREFIX) {
                    out.push((IdentifierKind::VisitorId, previous_id.clone()));
                }
                out.extend(platform_user_id(user_id));
            }
            Self::Obs(Observation::Person { user_id, .. }) => {
                out.extend(platform_user_id(user_id));
            }
            Self::Signup(g) => out.extend(platform_user_id(&g.user_id)),
            Self::Group(g) => out.extend(platform_user_id(&g.user_id)),
        }
        out
    }
}

/// `UserId` for an analytics user id that is a Wrapt user id (a UUID), in the normalised
/// lowercase hyphenated form the privacy service hashes.
fn platform_user_id(user_id: &str) -> Option<(IdentifierKind, String)> {
    Uuid::parse_str(user_id)
        .ok()
        .map(|u| (IdentifierKind::UserId, u.hyphenated().to_string()))
}

async fn read_inputs(
    deps: &IdentityDeps,
    database: &str,
    from_ms: i64,
    to_ms: i64,
) -> Result<Vec<Work>, AnalyticsError> {
    let Some(ch) = &deps.base.clickhouse else {
        return Ok(Vec::new());
    };
    let window = format!(
        "_inserted_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC')
         AND _inserted_at <= fromUnixTimestamp64Milli({to_ms}, 'UTC')"
    );
    let filters = "is_bot = 0 AND consent_analytics NOT IN ('exempt', 'denied')";
    // Numbers only are formatted into the statements.
    let links_sql = format!(
        "SELECT namespace, event, anonymous_id, user_id,
                toInt64(toUnixTimestamp64Milli(min(timestamp))) AS first_ms
           FROM (SELECT uuid, namespace, event, anonymous_id, user_id, timestamp
                   FROM `{database}`.events
                  WHERE {window} AND {filters}
                    AND (event IN ('$identify', '$alias') OR (anonymous_id != '' AND user_id != ''))
                  LIMIT 1 BY uuid)
          GROUP BY namespace, event, anonymous_id, user_id
          ORDER BY first_ms, namespace, anonymous_id, user_id"
    );
    let groups_sql = format!(
        "SELECT namespace, user_id, account_id,
                toInt64(toUnixTimestamp64Milli(timestamp)) AS ts_ms,
                toJSONString(properties) AS props
           FROM `{database}`.events
          WHERE {window} AND {filters} AND event = '$groupidentify' AND account_id != ''
          ORDER BY ts_ms, uuid LIMIT 1 BY uuid"
    );
    // `ingested_ms` is the later of the queue row and the event row insert, so the sessions job
    // has passed it once its cursor has (the hand-off readiness rule, DT5c D5). A browser that was
    // offline sends an event later than it happened, so `told_ms` can be before `received_ms`.
    let traits_sql = format!(
        "SELECT q.namespace AS namespace, q.user_id AS user_id, q.anonymous_id AS anonymous_id,
                q.traits AS traits, toInt64(toUnixTimestamp64Milli(q.received_at)) AS received_ms,
                q.uuid AS uuid,
                toInt64(toUnixTimestamp64Milli(greatest(q._inserted_at,
                        ifNull(e.inserted, q._inserted_at)))) AS ingested_ms,
                toInt64(toUnixTimestamp64Milli(if(e.property_id = 0, q.received_at,
                        least(e.happened, q.received_at)))) AS told_ms,
                e.property_id AS property
           FROM `{database}`.identify_pii_queue AS q
           LEFT JOIN (SELECT uuid, max(_inserted_at) AS inserted, min(timestamp) AS happened,
                             any(property_id) AS property_id FROM `{database}`.events
                       WHERE uuid IN (SELECT uuid FROM `{database}`.identify_pii_queue
                                       WHERE {window})
                       GROUP BY uuid) AS e ON e.uuid = q.uuid
          WHERE q._inserted_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC')
            AND q._inserted_at <= fromUnixTimestamp64Milli({to_ms}, 'UTC')
          ORDER BY received_ms, q.uuid LIMIT 1 BY q.uuid"
    );
    let signups_sql = format!(
        "SELECT namespace, user_id, uuid, toInt64(toUnixTimestamp64Milli(timestamp)) AS ts_ms,
                toInt64(toUnixTimestamp64Milli(_inserted_at)) AS ingested_ms
           FROM `{database}`.events
          WHERE {window} AND {filters} AND event = 'signup_completed' AND user_id != ''
          ORDER BY ts_ms, uuid LIMIT 1 BY uuid"
    );
    let map = |e: clickhouse::error::Error| unavailable(ch.map_error(&e));
    let links: Vec<LinkEvent> = ch
        .client()
        .query_raw(&links_sql)
        .fetch_all()
        .await
        .map_err(map)?;
    let groups: Vec<GroupEvent> = ch
        .client()
        .query_raw(&groups_sql)
        .fetch_all()
        .await
        .map_err(map)?;
    let traits: Vec<TraitEvent> = ch
        .client()
        .query_raw(&traits_sql)
        .fetch_all()
        .await
        .map_err(map)?;

    let signups: Vec<SignupEvent> = ch
        .client()
        .query_raw(&signups_sql)
        .fetch_all()
        .await
        .map_err(map)?;

    let mut work = Vec::new();
    for t in traits {
        let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(&t.traits) else {
            continue;
        };
        let SplitTraits {
            email,
            name,
            form,
            how_heard,
            rest,
        } = split_traits(&parsed);
        let mut user_id = t.user_id;
        if user_id.is_empty() {
            // A form identify of an anonymous visitor (ADR-0062 rule 6, DT5c D3): the person is
            // the email-only person. Anything else without a user id stays dropped.
            match (&email, form.is_some()) {
                (Some(email), true) => user_id = super::email_user_id(email),
                _ => continue,
            }
        }
        work.push(Work::Trait(TraitItem {
            namespace: t.namespace,
            user_id,
            anonymous_id: t.anonymous_id,
            form: form.is_some() && email.is_some(),
            email,
            name,
            how_heard,
            rest,
            received_ms: t.received_ms,
            event_uuid: t.uuid,
            ingested_ms: t.ingested_ms,
            told_ms: t.told_ms,
            property: i16::try_from(t.property).unwrap_or(0),
        }));
    }
    for s in signups {
        work.push(Work::Signup(SignupItem {
            namespace: s.namespace,
            user_id: s.user_id,
            event_uuid: s.uuid,
            at_ms: s.ts_ms,
            ingested_ms: s.ingested_ms,
        }));
    }
    for l in links {
        let LinkEvent {
            namespace,
            event,
            anonymous_id,
            user_id,
            first_ms,
        } = l;
        if user_id.is_empty() {
            continue;
        }
        let obs = if event == "$alias" {
            if anonymous_id.is_empty() {
                Observation::Person {
                    namespace,
                    user_id,
                    at_ms: first_ms,
                }
            } else {
                Observation::Alias {
                    namespace,
                    previous_id: anonymous_id,
                    user_id,
                    at_ms: first_ms,
                }
            }
        } else if anonymous_id.is_empty() {
            Observation::Person {
                namespace,
                user_id,
                at_ms: first_ms,
            }
        } else {
            Observation::Identify {
                namespace,
                anonymous_id,
                user_id,
                at_ms: first_ms,
            }
        };
        work.push(Work::Obs(obs));
    }
    for g in groups {
        let Ok(props) = serde_json::from_str::<Value>(&g.props) else {
            continue;
        };
        let traits = props
            .get("traits")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let name = traits
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let is_admin = traits.get("is_admin").and_then(Value::as_bool).or_else(|| {
            traits
                .get("member_role")
                .and_then(Value::as_str)
                .map(|r| matches!(r, "admin" | "owner"))
        });
        let mut rest = split_traits(&traits).rest;
        rest.remove("is_admin");
        rest.remove("member_role");
        work.push(Work::Group(GroupItem {
            namespace: g.namespace,
            account_id: g.account_id,
            user_id: g.user_id,
            name,
            rest,
            is_admin,
            at_ms: g.ts_ms,
        }));
    }
    Ok(work)
}

// -- the cursor ---------------------------------------------------------------------------------

pub(crate) async fn read_cursor(
    conn: &mut sqlx::postgres::PgConnection,
    job: &str,
) -> Result<Option<Timestamp>, AnalyticsError> {
    let row: Option<Option<Timestamp>> =
        sqlx::query_scalar("SELECT cursor FROM analytics.job_cursor WHERE job = $1")
            .bind(job)
            .fetch_optional(conn)
            .await
            .map_err(unavailable)?;
    Ok(row.flatten())
}

pub(crate) async fn write_cursor(
    conn: &mut sqlx::postgres::PgConnection,
    job: &str,
    cursor: Timestamp,
    now: Timestamp,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.job_cursor (job, cursor, updated_at) VALUES ($1, $2, $3)
         ON CONFLICT (job) DO UPDATE SET cursor = EXCLUDED.cursor, updated_at = EXCLUDED.updated_at",
    )
    .bind(job)
    .bind(cursor)
    .bind(now)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(())
}

// -- applying a chunk ---------------------------------------------------------------------------

async fn load_graph(
    conn: &mut sqlx::postgres::PgConnection,
    observations: &[Observation],
) -> Result<Graph, AnalyticsError> {
    let mut users: BTreeSet<(String, String)> = BTreeSet::new();
    let mut anons: BTreeSet<(String, String)> = BTreeSet::new();
    let mut email_people: BTreeSet<Uuid> = BTreeSet::new();
    for o in observations {
        match o {
            Observation::Person {
                namespace, user_id, ..
            } => {
                users.insert((namespace.clone(), user_id.clone()));
            }
            Observation::Identify {
                namespace,
                anonymous_id,
                user_id,
                ..
            } => {
                users.insert((namespace.clone(), user_id.clone()));
                anons.insert((namespace.clone(), anonymous_id.clone()));
            }
            Observation::Alias {
                namespace,
                previous_id,
                user_id,
                ..
            } => {
                users.insert((namespace.clone(), user_id.clone()));
                if previous_id.starts_with(EMAIL_PREFIX) {
                    users.insert((namespace.clone(), previous_id.clone()));
                    email_people.insert(person_id_for_user(namespace, previous_id));
                } else {
                    anons.insert((namespace.clone(), previous_id.clone()));
                }
            }
        }
    }
    let mut graph = Graph::default();
    let (uns, uids): (Vec<_>, Vec<_>) = users.into_iter().unzip();
    let (ans, aids): (Vec<_>, Vec<_>) = anons.into_iter().unzip();
    let person_rows = |rows: Vec<sqlx::postgres::PgRow>, graph: &mut Graph| {
        for r in rows {
            let id: Uuid = r.try_get("person_id").map_err(unavailable)?;
            graph.persons.insert(
                id,
                PersonState {
                    namespace: r.try_get("namespace").map_err(unavailable)?,
                    user_id: r.try_get("user_id").map_err(unavailable)?,
                    merged_into: r.try_get("merged_into").map_err(unavailable)?,
                },
            );
        }
        Ok::<(), AnalyticsError>(())
    };
    let link_rows = |rows: Vec<sqlx::postgres::PgRow>, graph: &mut Graph| {
        for r in rows {
            let compacted: Option<Timestamp> = r.try_get("compacted_at").map_err(unavailable)?;
            graph.links.insert(
                (
                    r.try_get("namespace").map_err(unavailable)?,
                    r.try_get("anonymous_id").map_err(unavailable)?,
                ),
                LinkState {
                    person_id: r.try_get("person_id").map_err(unavailable)?,
                    compacted: compacted.is_some(),
                },
            );
        }
        Ok::<(), AnalyticsError>(())
    };
    person_rows(
        sqlx::query(
            "SELECT person_id, namespace, user_id, merged_into FROM analytics.person
              WHERE (namespace, user_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))",
        )
        .bind(&uns)
        .bind(&uids)
        .fetch_all(&mut *conn)
        .await
        .map_err(unavailable)?,
        &mut graph,
    )?;
    link_rows(
        sqlx::query(
            "SELECT namespace, anonymous_id, person_id, compacted_at FROM analytics.identity_link
              WHERE (namespace, anonymous_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))",
        )
        .bind(&ans)
        .bind(&aids)
        .fetch_all(&mut *conn)
        .await
        .map_err(unavailable)?,
        &mut graph,
    )?;
    // A merge re-points everything that points at the email person.
    if !email_people.is_empty() {
        let ids: Vec<Uuid> = email_people.into_iter().collect();
        link_rows(
            sqlx::query(
                "SELECT namespace, anonymous_id, person_id, compacted_at FROM analytics.identity_link
                  WHERE person_id = ANY($1)",
            )
            .bind(&ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(unavailable)?,
            &mut graph,
        )?;
        person_rows(
            sqlx::query(
                "SELECT person_id, namespace, user_id, merged_into FROM analytics.person
                  WHERE merged_into = ANY($1)",
            )
            .bind(&ids)
            .fetch_all(&mut *conn)
            .await
            .map_err(unavailable)?,
            &mut graph,
        )?;
    }
    // The persons the loaded links and merges point at.
    for _ in 0..3 {
        let missing: Vec<Uuid> = graph
            .links
            .values()
            .map(|l| l.person_id)
            .chain(graph.persons.values().filter_map(|p| p.merged_into))
            .filter(|id| !graph.persons.contains_key(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if missing.is_empty() {
            break;
        }
        person_rows(
            sqlx::query(
                "SELECT person_id, namespace, user_id, merged_into FROM analytics.person
                  WHERE person_id = ANY($1)",
            )
            .bind(&missing)
            .fetch_all(&mut *conn)
            .await
            .map_err(unavailable)?,
            &mut graph,
        )?;
    }
    Ok(graph)
}

fn apply_to(report: &mut IdentityReport, changes: &[Change]) {
    for c in changes {
        match c {
            Change::Person { .. } => report.persons_created += 1,
            Change::Link { .. } => report.links_written += 1,
            Change::Merge { .. } => report.merges += 1,
        }
    }
}

/// Writes the resolver's changes in three set-based phases (persons, links, merges), a constant
/// number of statements whatever the chunk size. Sequence numbers still come from `nextval` in
/// input order. Repeated keys collapse as the sequential writes did: a person keeps its first
/// row; a link keeps the FIRST `first_seen` and the LAST target and source (the upsert never
/// rewrote `first_seen`); a merge of the same `from_person` keeps the last target.
async fn write_changes(
    tx: &mut Tx,
    changes: &[Change],
    now: Timestamp,
) -> Result<(), AnalyticsError> {
    // Persons.
    let mut seen_persons: HashSet<(&str, &str)> = HashSet::new();
    let (mut ids, mut spaces, mut users, mut ats) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for c in changes {
        if let Change::Person {
            namespace,
            user_id,
            person_id,
            at_ms,
        } = c
            && seen_persons.insert((namespace, user_id))
        {
            ids.push(*person_id);
            spaces.push(namespace.as_str());
            users.push(user_id.as_str());
            ats.push(*at_ms);
        }
    }
    if !ids.is_empty() {
        sqlx::query(
            "INSERT INTO analytics.person
                 (person_id, namespace, user_id, first_seen, seq, created_at, updated_at)
             SELECT t.person_id, t.namespace, t.user_id,
                    timestamptz 'epoch' + t.ms * interval '1 millisecond',
                    nextval('analytics.identity_seq'), $5, $5
               FROM unnest($1::uuid[], $2::text[], $3::text[], $4::int8[])
                    WITH ORDINALITY AS t(person_id, namespace, user_id, ms, ord)
              ORDER BY t.ord
             ON CONFLICT (namespace, user_id) DO NOTHING",
        )
        .bind(&ids)
        .bind(&spaces)
        .bind(&users)
        .bind(&ats)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }

    // Links: one row per key, at the position of its last change.
    struct LinkRow<'a> {
        namespace: &'a str,
        anonymous_id: &'a str,
        person_id: Uuid,
        source: &'static str,
        first_ms: i64,
    }
    let mut links: Vec<Option<LinkRow<'_>>> = Vec::new();
    let mut at: HashMap<(&str, &str), usize> = HashMap::new();
    for c in changes {
        if let Change::Link {
            namespace,
            anonymous_id,
            person_id,
            source,
            at_ms,
        } = c
        {
            let first_ms = match at.get(&(namespace.as_str(), anonymous_id.as_str())) {
                Some(&i) => links[i].take().map_or(*at_ms, |old| old.first_ms),
                None => *at_ms,
            };
            at.insert((namespace, anonymous_id), links.len());
            links.push(Some(LinkRow {
                namespace,
                anonymous_id,
                person_id: *person_id,
                source: source.as_str(),
                first_ms,
            }));
        }
    }
    let links: Vec<LinkRow<'_>> = links.into_iter().flatten().collect();
    if !links.is_empty() {
        sqlx::query(
            "INSERT INTO analytics.identity_link
                 (namespace, anonymous_id, person_id, source, seq, first_seen)
             SELECT t.namespace, t.anonymous_id, t.person_id, t.source,
                    nextval('analytics.identity_seq'),
                    timestamptz 'epoch' + t.ms * interval '1 millisecond'
               FROM unnest($1::text[], $2::text[], $3::uuid[], $4::text[], $5::int8[])
                    WITH ORDINALITY AS t(namespace, anonymous_id, person_id, source, ms, ord)
              ORDER BY t.ord
             ON CONFLICT (namespace, anonymous_id) DO UPDATE
                SET person_id = EXCLUDED.person_id, source = EXCLUDED.source,
                    seq = EXCLUDED.seq, compacted_at = NULL",
        )
        .bind(links.iter().map(|l| l.namespace).collect::<Vec<_>>())
        .bind(links.iter().map(|l| l.anonymous_id).collect::<Vec<_>>())
        .bind(links.iter().map(|l| l.person_id).collect::<Vec<_>>())
        .bind(links.iter().map(|l| l.source).collect::<Vec<_>>())
        .bind(links.iter().map(|l| l.first_ms).collect::<Vec<_>>())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }

    // Merges: one row per `from_person`, at the position of its last change.
    let mut merges: Vec<Option<(&str, Uuid, Uuid)>> = Vec::new();
    let mut at: HashMap<Uuid, usize> = HashMap::new();
    for c in changes {
        if let Change::Merge {
            namespace,
            from_person,
            to_person,
            ..
        } = c
        {
            if let Some(&i) = at.get(from_person) {
                merges[i] = None;
            }
            at.insert(*from_person, merges.len());
            merges.push(Some((namespace.as_str(), *from_person, *to_person)));
        }
    }
    let merges: Vec<(&str, Uuid, Uuid)> = merges.into_iter().flatten().collect();
    if !merges.is_empty() {
        let moved: HashSet<Uuid> = sqlx::query_scalar(
            "UPDATE analytics.person p
                SET merged_into = t.to_person, seq = t.seq, updated_at = $3
               FROM (SELECT from_person, to_person, nextval('analytics.identity_seq') AS seq
                       FROM unnest($1::uuid[], $2::uuid[])
                            WITH ORDINALITY AS u(from_person, to_person, ord)
                      ORDER BY u.ord) t
              WHERE p.person_id = t.from_person AND p.merged_into IS DISTINCT FROM t.to_person
          RETURNING p.person_id",
        )
        .bind(merges.iter().map(|m| m.1).collect::<Vec<_>>())
        .bind(merges.iter().map(|m| m.2).collect::<Vec<_>>())
        .bind(now)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .into_iter()
        .collect();
        let moved: Vec<&(&str, Uuid, Uuid)> =
            merges.iter().filter(|m| moved.contains(&m.1)).collect();
        if !moved.is_empty() {
            sqlx::query(
                "INSERT INTO analytics.person_merge
                     (namespace, from_person, to_person, reason, actor, created_at)
                 SELECT t.namespace, t.from_person, t.to_person, 'alias', $4, $5
                   FROM unnest($1::text[], $2::uuid[], $3::uuid[])
                        WITH ORDINALITY AS t(namespace, from_person, to_person, ord)
                  ORDER BY t.ord",
            )
            .bind(moved.iter().map(|m| m.0).collect::<Vec<_>>())
            .bind(moved.iter().map(|m| m.1).collect::<Vec<_>>())
            .bind(moved.iter().map(|m| m.2).collect::<Vec<_>>())
            .bind(sqlx::types::Json(json!({"job": IDENTITY_KIND})))
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
    }
    Ok(())
}

/// Writes the hand-off records in one statement and returns how many were new.
async fn write_identifications(
    tx: &mut Tx,
    items: &[Identification],
    now: Timestamp,
) -> Result<u64, AnalyticsError> {
    if items.is_empty() {
        return Ok(0);
    }
    let done = sqlx::query(
        "INSERT INTO analytics.identification
             (event_uuid, namespace, person_id, via, occurred_at, ingested_at, created_at)
         SELECT t.event_uuid, t.namespace, t.person_id, t.via,
                timestamptz 'epoch' + t.occurred_ms * interval '1 millisecond',
                timestamptz 'epoch' + t.ingested_ms * interval '1 millisecond', $7
           FROM unnest($1::uuid[], $2::text[], $3::uuid[], $4::text[], $5::int8[], $6::int8[])
                WITH ORDINALITY AS t(event_uuid, namespace, person_id, via, occurred_ms,
                                     ingested_ms, ord)
          ORDER BY t.ord
         ON CONFLICT (event_uuid) DO NOTHING",
    )
    .bind(items.iter().map(|i| i.event_uuid).collect::<Vec<_>>())
    .bind(
        items
            .iter()
            .map(|i| i.namespace.as_str())
            .collect::<Vec<_>>(),
    )
    .bind(items.iter().map(|i| i.person_id).collect::<Vec<_>>())
    .bind(items.iter().map(|i| i.via).collect::<Vec<_>>())
    .bind(items.iter().map(|i| i.occurred_ms).collect::<Vec<_>>())
    .bind(items.iter().map(|i| i.ingested_ms).collect::<Vec<_>>())
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(done.rows_affected())
}

/// The `(namespace, account_id)` pairs of the accounts any of `persons` belongs to.
async fn accounts_of_persons(
    tx: &mut Tx,
    persons: &[Uuid],
) -> Result<Vec<(String, String)>, AnalyticsError> {
    if persons.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT namespace, account_id FROM analytics.account_member WHERE person_id = ANY($1)",
    )
    .bind(persons)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The graph writes of one chunk, for the statement-count tests.
#[doc(hidden)]
#[derive(Debug, Default)]
pub struct GraphWriteForTest {
    /// The resolver's changes.
    pub changes: Vec<Change>,
    /// `(event_uuid, namespace, person_id, via, occurred_ms, ingested_ms)`, `via` is `form` or
    /// `signup`.
    pub identifications: Vec<(Uuid, String, Uuid, &'static str, i64, i64)>,
    /// Persons whose email domain changed.
    pub domain_persons: Vec<Uuid>,
}

/// Runs the chunk's independent set-based writes in one transaction: the same functions
/// `apply_chunk` calls. Returns the new identification rows and the accounts of the domain
/// persons.
///
/// # Errors
/// A store failure.
#[doc(hidden)]
pub async fn write_graph_for_test(
    db: &wrapt_db::Db,
    cx: &Ctx,
    input: &GraphWriteForTest,
) -> Result<(u64, Vec<(String, String)>), AnalyticsError> {
    let now = cx.now();
    let mut tx = crate::fence::begin_write(db, cx).await?;
    write_changes(&mut tx, &input.changes, now).await?;
    let items: Vec<Identification> = input
        .identifications
        .iter()
        .map(
            |(event_uuid, namespace, person_id, via, occurred_ms, ingested_ms)| Identification {
                event_uuid: *event_uuid,
                namespace: namespace.clone(),
                person_id: *person_id,
                via,
                occurred_ms: *occurred_ms,
                ingested_ms: *ingested_ms,
            },
        )
        .collect();
    let new = write_identifications(&mut tx, &items, now).await?;
    let accounts = accounts_of_persons(&mut tx, &input.domain_persons).await?;
    tx.commit().await.map_err(unavailable)?;
    Ok((new, accounts))
}

/// A hand-off record to write (`analytics.identification`).
struct Identification {
    event_uuid: Uuid,
    namespace: String,
    person_id: Uuid,
    via: &'static str,
    occurred_ms: i64,
    ingested_ms: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Dirty {
    Updated,
    Created,
}

/// Applies a person's trait row; returns whether anything changed and whether the email domain
/// changed. The first address says since when one is known; a later one only whether a website told
/// it.
async fn apply_trait(
    tx: &mut Tx,
    t: &TraitItem,
    now: Timestamp,
) -> Result<(bool, bool), AnalyticsError> {
    let domain = t.email.as_deref().and_then(email_domain);
    // The answer is kept in the Postgres traits only (the push strips it).
    let mut patch = t.rest.clone();
    if let Some(answer) = &t.how_heard {
        patch.insert(HOW_HEARD_TRAIT.to_owned(), Value::String(answer.clone()));
    }
    let old: Option<Option<String>> = sqlx::query_scalar(
        "SELECT email_domain FROM analytics.person WHERE namespace = $1 AND user_id = $2",
    )
    .bind(&t.namespace)
    .bind(&t.user_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let done = sqlx::query(
        "UPDATE analytics.person
            SET email = COALESCE($3, email), name = COALESCE($4, name),
                email_domain = COALESCE($5, email_domain), traits = traits || $6,
                traits_at = $7, seq = nextval('analytics.identity_seq'), updated_at = $8,
                email_known_at = CASE WHEN email IS NULL AND $3 IS NOT NULL THEN $9
                                      ELSE email_known_at END,
                email_from_site = CASE WHEN $3 IS NULL OR $3 = email THEN email_from_site
                    ELSE (SELECT s.kind = 'web' FROM analytics.property s WHERE s.id = $10) END
          WHERE namespace = $1 AND user_id = $2
            AND (traits_at IS NULL OR traits_at <= $7)
            AND (COALESCE($3, email), COALESCE($4, name), COALESCE($5, email_domain), traits || $6)
                IS DISTINCT FROM (email, name, email_domain, traits)",
    )
    .bind(&t.namespace)
    .bind(&t.user_id)
    .bind(&t.email)
    .bind(&t.name)
    .bind(&domain)
    .bind(sqlx::types::Json(&patch))
    .bind(ts(t.received_ms))
    .bind(now)
    .bind(ts(t.told_ms))
    .bind(t.property)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    let changed = done.rows_affected() > 0;
    let domain_changed = changed && domain.is_some() && old.flatten() != domain;
    Ok((changed, domain_changed))
}

/// Adds what the trait rows of a chunk say about addresses their persons have by now: that one was
/// told earlier (the rows do not come in the order of the events), and that a website told it too.
/// An address from before `email_known_at` was kept stays without a time.
async fn complete_addresses(
    tx: &mut Tx,
    traits: &[&TraitItem],
    now: Timestamp,
) -> Result<(), AnalyticsError> {
    let told: Vec<(&TraitItem, &str)> = traits
        .iter()
        .filter_map(|t| Some((*t, t.email.as_deref()?)))
        .collect();
    if told.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE analytics.person p
            SET email_known_at = CASE WHEN t.at < p.email_known_at THEN t.at
                                      ELSE p.email_known_at END,
                email_from_site = CASE WHEN t.by_site THEN true ELSE p.email_from_site END,
                seq = nextval('analytics.identity_seq'), updated_at = $6
           FROM (SELECT u.namespace, u.user_id, u.email,
                        min(timestamptz 'epoch' + u.ms * interval '1 millisecond') AS at,
                        bool_or(s.kind = 'web') AS by_site
                   FROM unnest($1::text[], $2::text[], $3::text[], $4::int8[], $5::int2[])
                        AS u(namespace, user_id, email, ms, property)
                   LEFT JOIN analytics.property s ON s.id = u.property
                  GROUP BY u.namespace, u.user_id, u.email) t
          WHERE p.namespace = t.namespace AND p.user_id = t.user_id AND p.email = t.email
            AND (t.at < p.email_known_at
                 OR (t.by_site AND p.email_from_site IS DISTINCT FROM true))",
    )
    .bind(
        told.iter()
            .map(|t| t.0.namespace.as_str())
            .collect::<Vec<_>>(),
    )
    .bind(
        told.iter()
            .map(|t| t.0.user_id.as_str())
            .collect::<Vec<_>>(),
    )
    .bind(told.iter().map(|t| t.1).collect::<Vec<_>>())
    .bind(told.iter().map(|t| t.0.told_ms).collect::<Vec<_>>())
    .bind(told.iter().map(|t| t.0.property).collect::<Vec<_>>())
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

async fn apply_group(
    tx: &mut Tx,
    g: &GroupItem,
    member: Option<Uuid>,
    now: Timestamp,
    dirty: &mut BTreeMap<(String, String), Dirty>,
) -> Result<(), AnalyticsError> {
    let key = (g.namespace.clone(), g.account_id.clone());
    let inserted: Option<bool> = sqlx::query_scalar(
        "INSERT INTO analytics.account AS a (namespace, account_id, name, traits, seq, created_at, updated_at)
         VALUES ($1, $2, $3, $4, nextval('analytics.identity_seq'), $5, $5)
         ON CONFLICT (namespace, account_id) DO UPDATE
            SET name = COALESCE(EXCLUDED.name, a.name), traits = a.traits || EXCLUDED.traits,
                seq = EXCLUDED.seq, updated_at = EXCLUDED.updated_at
          WHERE (COALESCE(EXCLUDED.name, a.name), a.traits || EXCLUDED.traits)
                IS DISTINCT FROM (a.name, a.traits)
         RETURNING (xmax = 0)",
    )
    .bind(&g.namespace)
    .bind(&g.account_id)
    .bind(&g.name)
    .bind(sqlx::types::Json(&g.rest))
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    match inserted {
        Some(true) => {
            dirty.insert(key.clone(), Dirty::Created);
        }
        Some(false) => {
            dirty.entry(key.clone()).or_insert(Dirty::Updated);
        }
        None => {}
    }
    if let Some(person) = member {
        let first = sqlx::query(
            "INSERT INTO analytics.account_member
                 (namespace, account_id, person_id, is_admin, seq, first_seen, last_seen)
             VALUES ($1, $2, $3, COALESCE($4, false), nextval('analytics.identity_seq'), $5, $5)
             ON CONFLICT (namespace, account_id, person_id) DO NOTHING",
        )
        .bind(&g.namespace)
        .bind(&g.account_id)
        .bind(person)
        .bind(g.is_admin)
        .bind(ts(g.at_ms))
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut changed = first.rows_affected() > 0;
        if !changed {
            let flipped = sqlx::query(
                "UPDATE analytics.account_member
                    SET is_admin = $4, seq = nextval('analytics.identity_seq')
                  WHERE namespace = $1 AND account_id = $2 AND person_id = $3
                    AND $4::boolean IS NOT NULL AND is_admin IS DISTINCT FROM $4",
            )
            .bind(&g.namespace)
            .bind(&g.account_id)
            .bind(person)
            .bind(g.is_admin)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            changed = flipped.rows_affected() > 0;
            sqlx::query(
                "UPDATE analytics.account_member SET last_seen = $4
                  WHERE namespace = $1 AND account_id = $2 AND person_id = $3 AND last_seen < $4",
            )
            .bind(&g.namespace)
            .bind(&g.account_id)
            .bind(person)
            .bind(ts(g.at_ms))
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        if changed {
            dirty.entry(key).or_insert(Dirty::Updated);
        }
    }
    Ok(())
}

async fn account_facts(
    tx: &mut Tx,
    namespace: &str,
    account_id: &str,
) -> Result<Option<(AccountFacts, i64)>, AnalyticsError> {
    let Some(row) = sqlx::query(
        "SELECT name, traits, seq FROM analytics.account WHERE namespace = $1 AND account_id = $2",
    )
    .bind(namespace)
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    else {
        return Ok(None);
    };
    let traits: sqlx::types::Json<Value> = row.try_get("traits").map_err(unavailable)?;
    let trait_text = |k: &str| {
        traits
            .0
            .get(k)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .filter(|s| !s.is_empty())
    };
    let members = sqlx::query(
        "SELECT COALESCE(p.email_domain, '') AS domain, m.is_admin
           FROM analytics.account_member m
           LEFT JOIN analytics.person p ON p.person_id = m.person_id
          WHERE m.namespace = $1 AND m.account_id = $2
          ORDER BY m.first_seen, m.person_id",
    )
    .bind(namespace)
    .bind(account_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut list = Vec::new();
    for m in members {
        list.push(AccountMemberDomain {
            email_domain: m.try_get("domain").map_err(unavailable)?,
            is_admin: m.try_get("is_admin").map_err(unavailable)?,
        });
    }
    Ok(Some((
        AccountFacts {
            namespace: namespace.to_owned(),
            account_id: account_id.to_owned(),
            name: row.try_get("name").map_err(unavailable)?,
            stripe_customer_id: trait_text("stripe_customer_id"),
            billing_source: trait_text("billing_source"),
            members: list,
        },
        row.try_get("seq").map_err(unavailable)?,
    )))
}

/// One chunk, one transaction.
async fn apply_chunk(
    deps: &IdentityDeps,
    cx: &Ctx,
    chunk: &[Work],
    privacy_blocked: &HashSet<(IdentifierKind, String)>,
    report: &mut IdentityReport,
) -> Result<(), AnalyticsError> {
    let now = cx.now();
    let mut tx = crate::fence::begin_write(&deps.base.db, cx).await?;
    // The erasure guard: the namespaces' locks first, then the tombstones.
    let namespaces: BTreeSet<&str> = chunk.iter().map(Work::namespace).collect();
    lock_namespaces(&mut tx, namespaces.iter().copied())
        .await
        .map_err(unavailable)?;
    let candidates: Vec<Candidate> = chunk
        .iter()
        .flat_map(Work::candidates)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let tombstoned = tombstoned_among(&mut tx, &candidates)
        .await
        .map_err(unavailable)?;
    let kept: Vec<&Work> = chunk
        .iter()
        .filter(|w| {
            let blocked = w.candidates().iter().any(|c| tombstoned.contains(c))
                || w.privacy_identifiers()
                    .iter()
                    .any(|i| privacy_blocked.contains(i));
            if blocked {
                report.skipped_erased += 1;
            }
            !blocked
        })
        .collect();

    // Persons first (trait rows), then links and merges, then group members.
    let mut observations: Vec<Observation> = Vec::new();
    for w in &kept {
        if let Work::Trait(t) = w {
            observations.push(Observation::Person {
                namespace: t.namespace.clone(),
                user_id: t.user_id.clone(),
                at_ms: t.received_ms,
            });
        }
    }
    for w in &kept {
        if let Work::Signup(g) = w {
            observations.push(Observation::Person {
                namespace: g.namespace.clone(),
                user_id: g.user_id.clone(),
                at_ms: g.at_ms,
            });
        }
    }
    for w in &kept {
        if let Work::Obs(o) = w {
            observations.push(o.clone());
        }
    }
    // A form identify without a user id links the anonymous id to the email-only person. (With a
    // user id the link comes from the event itself.)
    for w in &kept {
        if let Work::Trait(t) = w
            && t.user_id.starts_with(EMAIL_PREFIX)
            && !t.anonymous_id.is_empty()
        {
            observations.push(Observation::Identify {
                namespace: t.namespace.clone(),
                anonymous_id: t.anonymous_id.clone(),
                user_id: t.user_id.clone(),
                at_ms: t.received_ms,
            });
        }
    }
    for w in &kept {
        if let Work::Group(g) = w
            && !g.user_id.is_empty()
        {
            observations.push(Observation::Person {
                namespace: g.namespace.clone(),
                user_id: g.user_id.clone(),
                at_ms: g.at_ms,
            });
        }
    }
    let graph = load_graph(&mut tx, &observations).await?;
    let mut resolver = Resolver::new(graph);
    for o in &observations {
        resolver.observe(o);
    }
    let canonical: HashMap<(String, String), Uuid> = kept
        .iter()
        .filter_map(|w| match w {
            Work::Group(g) if !g.user_id.is_empty() => Some((
                (g.namespace.clone(), g.user_id.clone()),
                resolver.canonical_of(person_id_for_user(&g.namespace, &g.user_id)),
            )),
            _ => None,
        })
        .collect();
    // The hand-off records (DT5c D4): the canonical person after this chunk's merges.
    let mut identifications: Vec<Identification> = Vec::new();
    for w in &kept {
        match w {
            Work::Trait(t) if t.form => identifications.push(Identification {
                event_uuid: t.event_uuid,
                namespace: t.namespace.clone(),
                person_id: resolver.canonical_of(person_id_for_user(&t.namespace, &t.user_id)),
                via: "form",
                occurred_ms: t.received_ms,
                ingested_ms: t.ingested_ms,
            }),
            Work::Signup(g) => identifications.push(Identification {
                event_uuid: g.event_uuid,
                namespace: g.namespace.clone(),
                person_id: resolver.canonical_of(person_id_for_user(&g.namespace, &g.user_id)),
                via: "signup",
                occurred_ms: g.at_ms,
                ingested_ms: g.ingested_ms,
            }),
            _ => {}
        }
    }
    let (changes, conflicts) = resolver.into_changes();
    report.conflicts += conflicts;
    apply_to(report, &changes);
    write_changes(&mut tx, &changes, now).await?;
    report.identifications += write_identifications(&mut tx, &identifications, now).await?;

    let mut dirty: BTreeMap<(String, String), Dirty> = BTreeMap::new();
    let mut domain_persons: Vec<Uuid> = Vec::new();
    for w in &kept {
        if let Work::Trait(t) = w {
            let (changed, domain_changed) = apply_trait(&mut tx, t, now).await?;
            if changed {
                report.traits_applied += 1;
            }
            if domain_changed {
                domain_persons.push(person_id_for_user(&t.namespace, &t.user_id));
            }
        }
    }
    let traits: Vec<&TraitItem> = kept
        .iter()
        .filter_map(|w| match w {
            Work::Trait(t) => Some(t),
            _ => None,
        })
        .collect();
    complete_addresses(&mut tx, &traits, now).await?;
    for key in accounts_of_persons(&mut tx, &domain_persons).await? {
        dirty.entry(key).or_insert(Dirty::Updated);
    }
    for w in &kept {
        if let Work::Group(g) = w {
            let member = canonical
                .get(&(g.namespace.clone(), g.user_id.clone()))
                .copied();
            apply_group(&mut tx, g, member, now, &mut dirty).await?;
        }
    }
    for ((namespace, account_id), kind) in dirty {
        if let Some((facts, seq)) = account_facts(&mut tx, &namespace, &account_id).await? {
            events::emit_account(&deps.events, &mut tx, kind == Dirty::Created, facts, seq).await?;
            match kind {
                Dirty::Created => report.accounts_created += 1,
                Dirty::Updated => report.accounts_updated += 1,
            }
        }
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

async fn privacy_blocked(
    deps: &IdentityDeps,
    cx: &Ctx,
    work: &[Work],
) -> Result<HashSet<(IdentifierKind, String)>, AnalyticsError> {
    let mut blocked = HashSet::new();
    let Some(privacy) = &deps.privacy else {
        return Ok(blocked);
    };
    // Each identifier of the run is checked once.
    let unique: BTreeSet<(IdentifierKind, String)> =
        work.iter().flat_map(Work::privacy_identifiers).collect();
    for (kind, value) in unique {
        if privacy
            .is_tombstoned(cx, kind, &value)
            .await
            .map_err(unavailable)?
        {
            blocked.insert((kind, value));
        }
    }
    Ok(blocked)
}

#[derive(Debug, clickhouse::Row, Deserialize)]
struct SeenAnonymous {
    namespace: String,
    anonymous_id: String,
}

/// Revives compacted links whose anonymous id sent any event in the window (plan D22): the
/// device kept its cookie past the compaction, so its events carry the anonymous person again and
/// must resolve to the user. The link is written again with a new `seq` and `compacted_at` NULL,
/// which the push turns into the override. Same namespace locks and erasure guards as the other
/// identity work: a tombstoned anonymous id is never revived.
async fn revive_compacted(
    deps: &IdentityDeps,
    cx: &Ctx,
    database: &str,
    from_ms: i64,
    to_ms: i64,
    report: &mut IdentityReport,
) -> Result<(), AnalyticsError> {
    let Some(ch) = &deps.base.clickhouse else {
        return Ok(());
    };
    let sql = format!(
        "SELECT DISTINCT namespace, anonymous_id FROM `{database}`.events
          WHERE _inserted_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC')
            AND _inserted_at <= fromUnixTimestamp64Milli({to_ms}, 'UTC')
            AND anonymous_id != '' AND is_bot = 0
            AND consent_analytics NOT IN ('exempt', 'denied')
          ORDER BY namespace, anonymous_id"
    );
    let seen: Vec<SeenAnonymous> = ch
        .client()
        .query_raw(&sql)
        .fetch_all()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    for chunk in seen.chunks(CHUNK) {
        let namespaces: Vec<&str> = chunk.iter().map(|a| a.namespace.as_str()).collect();
        let ids: Vec<&str> = chunk.iter().map(|a| a.anonymous_id.as_str()).collect();
        let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        let hits: Vec<(String, String)> = sqlx::query_as(
            "SELECT namespace, anonymous_id FROM analytics.identity_link
              WHERE compacted_at IS NOT NULL
                AND (namespace, anonymous_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))",
        )
        .bind(&namespaces)
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        if hits.is_empty() {
            continue;
        }
        drop(tx);
        // The platform privacy service (ADR-0019) first, then the locks and the tombstones.
        let mut allowed = Vec::new();
        for (namespace, anonymous_id) in hits {
            let blocked = match &deps.privacy {
                Some(privacy) => privacy
                    .is_tombstoned(cx, IdentifierKind::VisitorId, &anonymous_id)
                    .await
                    .map_err(unavailable)?,
                None => false,
            };
            if !blocked {
                allowed.push((namespace, anonymous_id));
            }
        }
        let mut tx = crate::fence::begin_write(&deps.base.db, cx).await?;
        lock_namespaces(&mut tx, allowed.iter().map(|(n, _)| n.as_str()))
            .await
            .map_err(unavailable)?;
        let candidates: Vec<Candidate> = allowed
            .iter()
            .flat_map(|(n, a)| anonymous_candidates(n, a))
            .collect();
        let tombstoned = tombstoned_among(&mut tx, &candidates)
            .await
            .map_err(unavailable)?;
        let live: Vec<&(String, String)> = allowed
            .iter()
            .filter(|(n, a)| {
                !anonymous_candidates(n, a)
                    .iter()
                    .any(|c| tombstoned.contains(c))
            })
            .collect();
        if live.is_empty() {
            continue;
        }
        let ns: Vec<&str> = live.iter().map(|(n, _)| n.as_str()).collect();
        let an: Vec<&str> = live.iter().map(|(_, a)| a.as_str()).collect();
        let done = sqlx::query(
            "UPDATE analytics.identity_link l
                SET seq = nextval('analytics.identity_seq'), compacted_at = NULL
              WHERE l.compacted_at IS NOT NULL
                AND (l.namespace, l.anonymous_id) IN (SELECT * FROM unnest($1::text[], $2::text[]))",
        )
        .bind(&ns)
        .bind(&an)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        report.revived += done.rows_affected();
    }
    Ok(())
}

/// One identity run (see the module documentation).
///
/// # Errors
/// A store or ClickHouse failure. The cursor moves only after the whole run succeeded.
pub async fn run_identity(deps: &IdentityDeps, cx: &Ctx) -> Result<IdentityReport, AnalyticsError> {
    crate::fence::check(&deps.base.db, cx).await?;
    let mut report = IdentityReport::default();
    let Some(ch) = &deps.base.clickhouse else {
        return Ok(report);
    };
    let Some(database) = ch.databases().get("analytics").map(str::to_owned) else {
        tracing::warn!("no analytics database is registered; no identity run");
        return Ok(report);
    };
    // (1) what an earlier run committed but could not push.
    report.pushed = push::push_pending(deps, cx).await?;

    let cursor = {
        let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
            .await
            .map_err(unavailable)?;
        read_cursor(&mut tx, CURSOR_JOB).await?
    };
    let map = |e: clickhouse::error::Error| unavailable(ch.map_error(&e));
    let from_ms = if let Some(cursor) = cursor {
        Some(cursor.as_jiff().as_millisecond() - OVERLAP_MS)
    } else {
        let sql = format!(
            "SELECT toInt64(toUnixTimestamp64Milli(min(m))) FROM (
                 SELECT min(_inserted_at) AS m FROM `{database}`.events
                 UNION ALL SELECT min(_inserted_at) AS m FROM `{database}`.identify_pii_queue)
              WHERE m > toDateTime64(1, 3, 'UTC')",
        );
        let first: i64 = ch.client().query_raw(&sql).fetch_one().await.map_err(map)?;
        (first > 0).then_some(first)
    };
    if let Some(from_ms) = from_ms {
        let sql = format!(
            "SELECT toInt64(toUnixTimestamp64Milli(max(m))) FROM (
                 SELECT max(_inserted_at) AS m FROM `{database}`.events
                  WHERE _inserted_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC')
                 UNION ALL SELECT max(_inserted_at) AS m FROM `{database}`.identify_pii_queue
                  WHERE _inserted_at >= fromUnixTimestamp64Milli({from_ms}, 'UTC'))",
        );
        let to_ms: i64 = ch.client().query_raw(&sql).fetch_one().await.map_err(map)?;
        if to_ms > 0 {
            let work = read_inputs(deps, &database, from_ms, to_ms).await?;
            report.rows_read = work.len() as u64;
            let blocked = privacy_blocked(deps, cx, &work).await?;
            for chunk in work.chunks(CHUNK) {
                apply_chunk(deps, cx, chunk, &blocked, &mut report).await?;
            }
            revive_compacted(deps, cx, &database, from_ms, to_ms, &mut report).await?;
            let pushed = push::push_pending(deps, cx).await?;
            report.pushed.persons += pushed.persons;
            report.pushed.links += pushed.links;
            report.pushed.overrides += pushed.overrides;
            report.pushed.accounts += pushed.accounts;
            report.pushed.members += pushed.members;
            let mut tx = crate::fence::begin_write(&deps.base.db, cx).await?;
            let next = cursor.map_or(ts(to_ms), |c| {
                if c.as_jiff().as_millisecond() > to_ms {
                    c
                } else {
                    ts(to_ms)
                }
            });
            write_cursor(&mut tx, CURSOR_JOB, next, cx.now()).await?;
            tx.commit().await.map_err(unavailable)?;
        }
    }
    report.activity_days = super::activity::run_daily(deps, cx, &database).await?;
    Ok(report)
}

// -- the job ------------------------------------------------------------------------------------

struct Identity {
    deps: IdentityDeps,
}

impl JobHandler for Identity {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("analytics", self.deps.base.clock.clone());
            if !self.deps.base.settings.is_on(&ENABLED, cx.principal()) {
                return Ok(());
            }
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_identity(&self.deps, &cx) => result.map(|report| {
                    tracing::debug!(?report, "analytics identity run");
                    if report.conflicts > 0 {
                        tracing::info!(conflicts = report.conflicts, "anonymous ids already linked to another user");
                    }
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics identity run failed");
                    JobError::retryable("the identity run failed")
                }),
            }
        })
    }
}

/// `analytics.identity`.
#[must_use]
pub fn identity_job(deps: IdentityDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: IDENTITY_KIND,
            queue: "default",
            max_attempts: 1,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(Identity { deps }),
    )
}

/// Every minute (ADR-0007's schedules have minute resolution; ADR-0062's 30 seconds becomes 60).
#[must_use]
pub fn identity_schedule() -> StaticSchedule {
    StaticSchedule {
        name: IDENTITY_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: IDENTITY_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_job_runs_every_minute_on_the_default_queue_without_overlap() {
        let schedule = identity_schedule();
        assert_eq!(schedule.cron, "* * * * *");
        assert_eq!(schedule.queue, None);
        assert!(matches!(schedule.misfire, Misfire::Skip));
        assert!(matches!(schedule.overlap, Overlap::Skip));
    }

    #[test]
    fn pii_traits_are_split_from_the_rest() {
        let traits = json!({
            "email": " Ada@Acme.Example ", "name": "Ada Lovelace", "plan": "team",
            "contact": "write to ada@acme.example", "phone": "+1 555 0100"
        });
        let Value::Object(map) = traits else {
            unreachable!()
        };
        let SplitTraits {
            email,
            name,
            form,
            rest,
            ..
        } = split_traits(&map);
        assert_eq!(email.as_deref(), Some("ada@acme.example"));
        assert_eq!(name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(form, None);
        assert_eq!(Value::Object(rest), json!({"plan": "team"}));
    }

    #[test]
    fn the_form_marker_is_returned_and_never_stored() {
        let traits = json!({"email": "ada@acme.example", "company": "Acme", "$hx_form": " lead "});
        let Value::Object(map) = traits else {
            unreachable!()
        };
        let split = split_traits(&map);
        assert_eq!(split.form.as_deref(), Some("lead"));
        assert_eq!(Value::Object(split.rest), json!({"company": "Acme"}));
    }

    #[test]
    fn the_how_heard_answer_is_returned_and_never_in_the_rest() {
        let traits = json!({"company": "Acme", "$hx_how_heard": "  a podcast, mail me at ada@acme.example  "});
        let Value::Object(map) = traits else {
            unreachable!()
        };
        let split = split_traits(&map);
        assert_eq!(
            split.how_heard.as_deref(),
            Some("a podcast, mail me at ada@acme.example")
        );
        assert_eq!(Value::Object(split.rest), json!({"company": "Acme"}));
        let long = json!({"$hx_how_heard": "x".repeat(900)});
        let Value::Object(map) = long else {
            unreachable!()
        };
        assert_eq!(split_traits(&map).how_heard.unwrap().chars().count(), 500);
    }

    #[test]
    fn nested_personal_data_is_dropped_from_the_rest() {
        let traits = json!({
            "plan": "team",
            "profile": {"email": "ada@shop.example", "name": "Ada", "tier": "gold"},
            "contacts": ["ada@shop.example", "keep"],
            "people": [{"first_name": "Ada", "role": "admin"}, {"note": "mail ada@shop.example"}],
            "deep": {"a": {"b": [{"phone": "+1 555 0100", "ok": 1}]}}
        });
        let Value::Object(map) = traits else {
            unreachable!()
        };
        let rest = split_traits(&map).rest;
        let text = Value::Object(rest.clone()).to_string();
        assert!(!text.contains("ada@shop.example"), "{text}");
        assert!(!text.contains("Ada"), "{text}");
        assert!(!text.contains("555"), "{text}");
        assert_eq!(
            Value::Object(rest),
            json!({
                "plan": "team",
                "profile": {"tier": "gold"},
                "contacts": ["keep"],
                "people": [{"role": "admin"}, {}],
                "deep": {"a": {"b": [{"ok": 1}]}}
            })
        );
    }
}
