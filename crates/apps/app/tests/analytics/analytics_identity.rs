//! The identity graph and job (DT3b B1, B2; plan D20, D23): `expand_subject`, the
//! merge rules through Postgres and ClickHouse, consent and bot filtering, personal data staying
//! in Postgres, the erasure guard, activity, versions and the override dictionary, and the
//! `product.account.*` events.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `WRAPT_TEST_CLICKHOUSE_*` and `WRAPT_TEST_S3_*` (each
//! test skips without them and fails under `CI`); time is a manual clock, ClickHouse keeps its
//! own `_inserted_at`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use support::analytics_world::{World, event as base_event, ms, uuid, world};
use uuid::Uuid;
use wrapt_analytics::{
    IdentityDeps, TombstoneKind, insert_tombstone, lock_namespaces, run_identity,
};
use wrapt_analytics_api::{IdentityService, SubjectIdentifiers};
use wrapt_analytics_ingest::ids::{person_id_for_anonymous, person_id_for_user};
use wrapt_analytics_ingest::rows::enums::{CONSENT_DENIED, CONSENT_EXEMPT};
use wrapt_analytics_ingest::rows::{EventRow, IdentifyPiiRow};
use wrapt_core::Ctx;
use wrapt_core::time::Clock as _;
use wrapt_privacy_api::IdentifierKind;

const NS: &str = "acme.example";
const OTHER: &str = "other.example";
const DAY: &str = "2026-10-26T10:00:00Z";

struct Fx {
    w: World,
    cx: Ctx,
}

impl Fx {
    async fn new(name: &str) -> Option<Self> {
        let w = world(name).await?;
        let cx = Ctx::system("identity-test", w.t.clock.clone());
        Some(Self { w, cx })
    }

    fn deps(&self, pepper: Option<&str>) -> IdentityDeps {
        let p = &self.w.t.app.platform;
        IdentityDeps {
            base: self.w.deps_with(self.w.handle.clone()),
            events: p.events.clone(),
            privacy: Some(Arc::new(p.privacy.clone())),
            email_pepper: pepper.map(|s| s.as_bytes().to_vec()),
        }
    }

    async fn run(&self) -> wrapt_analytics::IdentityReport {
        run_identity(&self.deps(Some("fictional-test-pepper")), &self.cx)
            .await
            .unwrap()
    }

    fn pg(&self) -> &sqlx::PgPool {
        self.w.t.test.admin()
    }

    async fn events(&self, rows: &[EventRow]) {
        self.w.ch_events(rows).await;
    }

    async fn traits(&self, rows: &[IdentifyPiiRow]) {
        let client = self.w.handle.insert_client().with_database(&self.w.db);
        let mut insert = client
            .insert::<IdentifyPiiRow>("identify_pii_queue")
            .await
            .unwrap();
        for row in rows {
            insert.write(row).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    async fn ch<T>(&self, sql: &str) -> Vec<T>
    where
        T: for<'a> clickhouse::Row<Value<'a> = T> + serde::de::DeserializeOwned + 'static,
    {
        self.w
            .handle
            .client()
            .query_raw(&sql.replace("{db}", &self.w.db))
            .fetch_all::<T>()
            .await
            .unwrap()
    }

    async fn ch_count(&self, sql: &str) -> u64 {
        self.w.ch_u64(sql).await
    }

    async fn scalar_i64(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(self.pg()).await.unwrap()
    }

    async fn link_target(&self, anon: &str) -> Option<Uuid> {
        sqlx::query_scalar(
            "SELECT person_id FROM analytics.identity_link WHERE namespace = $1 AND anonymous_id = $2",
        )
        .bind(NS)
        .bind(anon)
        .fetch_optional(self.pg())
        .await
        .unwrap()
    }

    async fn tombstone(&self, kind: TombstoneKind, namespace: &str, id: &str) {
        let mut tx = self.pg().begin().await.unwrap();
        lock_namespaces(&mut tx, [NS]).await.unwrap();
        insert_tombstone(&mut tx, kind, namespace, id, self.w.t.clock.now())
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

/// An event with explicit ids at `at`.
fn ev(n: u128, event: &str, anon: &str, user: &str, at: &str) -> EventRow {
    let mut e = base_event(n, 1, n, at, 1);
    e.event = event.into();
    e.anonymous_id = anon.into();
    e.user_id = user.into();
    e.timestamp = ms(at);
    e.person_id = if user.is_empty() {
        person_id_for_anonymous(NS, anon)
    } else {
        person_id_for_user(NS, user)
    };
    e
}

fn pii(n: u128, user: &str, anon: &str, traits: &Value) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: NS.into(),
        person_id: person_id_for_user(NS, user),
        user_id: user.into(),
        anonymous_id: anon.into(),
        traits: traits.to_string(),
        received_at: ms(DAY),
        uuid: uuid(n),
        batch_id: uuid(1),
    }
}

fn subject() -> SubjectIdentifiers {
    SubjectIdentifiers::default()
}

async fn seed_graph(fx: &Fx) {
    // u1 (email ada), anonymous ids a1 and a2 linked to it, and the email-only person of the same
    // address merged into u1 (rule 6); the same ids exist in another namespace.
    let email_key = wrapt_analytics::email_user_id("ada@acme.example");
    let sql = [
        format!(
            "INSERT INTO analytics.person (person_id, namespace, user_id, email, email_domain, first_seen, seq, created_at, updated_at)
             VALUES ('{u1}', '{NS}', 'u1', 'ada@acme.example', 'acme.example', now(), nextval('analytics.identity_seq'), now(), now()),
                    ('{e}', '{NS}', '{email_key}', 'ada@acme.example', 'acme.example', now(), nextval('analytics.identity_seq'), now(), now()),
                    ('{o1}', '{OTHER}', 'u1', NULL, NULL, now(), nextval('analytics.identity_seq'), now(), now())",
            u1 = person_id_for_user(NS, "u1"),
            e = person_id_for_user(NS, &email_key),
            o1 = person_id_for_user(OTHER, "u1"),
        ),
        format!(
            "UPDATE analytics.person SET merged_into = '{}' WHERE person_id = '{}'",
            person_id_for_user(NS, "u1"),
            person_id_for_user(NS, &email_key)
        ),
        format!(
            "INSERT INTO analytics.identity_link (namespace, anonymous_id, person_id, source, seq, first_seen)
             VALUES ('{NS}', 'a1', '{u1}', 'identify', nextval('analytics.identity_seq'), now()),
                    ('{NS}', 'a2', '{u1}', 'alias', nextval('analytics.identity_seq'), now()),
                    ('{OTHER}', 'a1', '{o1}', 'identify', nextval('analytics.identity_seq'), now())",
            u1 = person_id_for_user(NS, "u1"),
            o1 = person_id_for_user(OTHER, "u1"),
        ),
    ];
    for s in sql {
        sqlx::query(sqlx::AssertSqlSafe(s))
            .execute(fx.pg())
            .await
            .unwrap();
    }
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

// -- B1: expand_subject --------------------------------------------------------------------------

#[tokio::test]
async fn expanding_an_email_finds_the_user_its_anonymous_history_and_the_merged_person() {
    let Some(fx) = Fx::new("identity_expand_email").await else {
        return;
    };
    seed_graph(&fx).await;
    let service = wrapt_analytics::service(fx.deps(None).base);
    let expanded = service
        .expand_subject(
            &fx.cx,
            &SubjectIdentifiers {
                emails: vec![" Ada@Acme.Example ".into()],
                ..subject()
            },
        )
        .await
        .unwrap();
    let email_key = wrapt_analytics::email_user_id("ada@acme.example");
    assert_eq!(expanded.user_ids[NS], set(&["u1", &email_key]));
    assert_eq!(expanded.anonymous_ids[NS], set(&["a1", "a2"]));
    assert!(expanded.person_ids.contains(&person_id_for_user(NS, "u1")));
    assert!(
        expanded
            .person_ids
            .contains(&person_id_for_user(NS, &email_key))
    );
    // The UUIDv5 person ids of the linked anonymous history are included.
    assert!(
        expanded
            .person_ids
            .contains(&person_id_for_anonymous(NS, "a1"))
    );
    assert!(
        expanded
            .person_ids
            .contains(&person_id_for_anonymous(NS, "a2"))
    );
    assert_eq!(expanded.emails, set(&["ada@acme.example"]));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn expanding_a_user_id_or_an_anonymous_id_reaches_the_same_footprint() {
    let Some(fx) = Fx::new("identity_expand_user").await else {
        return;
    };
    seed_graph(&fx).await;
    let service = wrapt_analytics::service(fx.deps(None).base);
    let by_user = service
        .expand_subject(
            &fx.cx,
            &SubjectIdentifiers {
                user_ids: [(NS.to_owned(), vec!["u1".to_owned()])].into(),
                ..subject()
            },
        )
        .await
        .unwrap();
    let by_anon = service
        .expand_subject(
            &fx.cx,
            &SubjectIdentifiers {
                anonymous_ids: [(NS.to_owned(), vec!["a2".to_owned()])].into(),
                ..subject()
            },
        )
        .await
        .unwrap();
    assert_eq!(by_user.anonymous_ids[NS], set(&["a1", "a2"]));
    assert_eq!(by_user, by_anon);
    // An unknown identifier is returned as given, with its deterministic person id.
    let unknown = service
        .expand_subject(
            &fx.cx,
            &SubjectIdentifiers {
                anonymous_ids: [(NS.to_owned(), vec!["nobody".to_owned()])].into(),
                ..subject()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        unknown.person_ids,
        [person_id_for_anonymous(NS, "nobody")].into()
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn namespaces_never_cross_in_an_expansion() {
    let Some(fx) = Fx::new("identity_expand_namespaces").await else {
        return;
    };
    seed_graph(&fx).await;
    let service = wrapt_analytics::service(fx.deps(None).base);
    let expanded = service
        .expand_subject(
            &fx.cx,
            &SubjectIdentifiers {
                user_ids: [(OTHER.to_owned(), vec!["u1".to_owned()])].into(),
                ..subject()
            },
        )
        .await
        .unwrap();
    assert_eq!(expanded.namespaces, set(&[OTHER]));
    assert!(!expanded.user_ids.contains_key(NS));
    assert!(!expanded.person_ids.contains(&person_id_for_user(NS, "u1")));
    assert!(
        !expanded
            .person_ids
            .contains(&person_id_for_anonymous(NS, "a2"))
    );
    assert_eq!(expanded.anonymous_ids[OTHER], set(&["a1"]));
    fx.w.cleanup().await;
}

#[tokio::test]
async fn only_an_administrator_or_the_system_may_expand() {
    let Some(fx) = Fx::new("identity_expand_forbidden").await else {
        return;
    };
    let service = wrapt_analytics::service(fx.deps(None).base);
    let user = wrapt_core::id::UserId::new();
    let member = Ctx::builder(
        wrapt_core::Actor::User { user_id: user },
        wrapt_core::principal::Principal::new(
            user,
            wrapt_core::principal::Role::Member,
            wrapt_core::principal::PrincipalKind::Session,
        ),
        fx.w.t.clock.clone(),
    )
    .build()
    .unwrap();
    let err = service
        .expand_subject(&member, &subject())
        .await
        .unwrap_err();
    assert_eq!(err, wrapt_analytics_api::AnalyticsError::Forbidden);
    fx.w.cleanup().await;
}

// -- B2: rules through the stores -----------------------------------------------------------------

#[tokio::test]
async fn rule_1_links_the_anonymous_id_and_writes_the_override_with_the_link_sequence() {
    let Some(fx) = Fx::new("identity_rule1").await else {
        return;
    };
    fx.events(&[
        ev(1, "$pageview", "a1", "", DAY),
        ev(2, "$identify", "a1", "u1", DAY),
    ])
    .await;
    let report = fx.run().await;
    assert_eq!((report.links_written, report.conflicts), (1, 0));
    assert_eq!(
        fx.link_target("a1").await,
        Some(person_id_for_user(NS, "u1"))
    );
    let seq = fx
        .scalar_i64("SELECT seq FROM analytics.identity_link WHERE anonymous_id = 'a1'")
        .await;
    // ClickHouse: the override, the link and the person carry version = sequence.
    let overrides: Vec<(String, String, u64)> = fx
        .ch("SELECT toString(old_person_id), toString(person_id), version FROM {db}.person_overrides")
        .await;
    assert_eq!(
        overrides,
        [(
            person_id_for_anonymous(NS, "a1").to_string(),
            person_id_for_user(NS, "u1").to_string(),
            u64::try_from(seq).unwrap()
        )]
    );
    let links: Vec<(String, u64)> = fx
        .ch("SELECT anonymous_id, version FROM {db}.identity_links")
        .await;
    assert_eq!(links, [("a1".to_owned(), u64::try_from(seq).unwrap())]);
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.persons WHERE user_id = 'u1'")
            .await,
        1
    );

    // A replay (the overlap window is read again) changes nothing, here or there.
    let again = fx.run().await;
    assert_eq!((again.links_written, again.persons_created), (0, 0));
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.person_overrides")
            .await,
        1
    );
    assert_eq!(fx.ch_count("SELECT count() FROM {db}.persons").await, 1);
    fx.w.cleanup().await;
}

#[tokio::test]
async fn rule_2_a_second_user_does_not_relink_and_the_conflict_is_counted() {
    let Some(fx) = Fx::new("identity_rule2").await else {
        return;
    };
    fx.events(&[
        ev(1, "$identify", "a1", "u1", "2026-10-26T10:00:00Z"),
        ev(2, "$identify", "a1", "u2", "2026-10-26T10:05:00Z"),
    ])
    .await;
    let report = fx.run().await;
    assert_eq!((report.links_written, report.conflicts), (1, 1));
    assert_eq!(
        fx.link_target("a1").await,
        Some(person_id_for_user(NS, "u1"))
    );
    // u2 still exists as a person of its own.
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person WHERE user_id IN ('u1', 'u2')")
            .await,
        2
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn rule_3_an_alias_links_its_previous_id_like_an_identify() {
    let Some(fx) = Fx::new("identity_rule3").await else {
        return;
    };
    // The edge stores an alias's previous id as the event's anonymous id.
    fx.events(&[ev(1, "$alias", "a9", "u1", DAY)]).await;
    fx.run().await;
    assert_eq!(
        fx.link_target("a9").await,
        Some(person_id_for_user(NS, "u1"))
    );
    let source: String =
        sqlx::query_scalar("SELECT source FROM analytics.identity_link WHERE anonymous_id = 'a9'")
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert_eq!(source, "alias");
    fx.w.cleanup().await;
}

#[tokio::test]
async fn rule_6_an_email_alias_merges_the_email_person_and_keeps_overrides_flat() {
    let Some(fx) = Fx::new("identity_rule6").await else {
        return;
    };
    let email = wrapt_analytics::email_user_id("grace@acme.example");
    fx.events(&[
        // A webinar form: the device a5 identified by email only.
        ev(1, "$identify", "a5", &email, "2026-10-26T09:00:00Z"),
        // Later the app aliases the email person to its user.
        ev(2, "$alias", &email, "u7", "2026-10-26T10:00:00Z"),
    ])
    .await;
    let report = fx.run().await;
    assert_eq!(report.merges, 1);
    let email_person = person_id_for_user(NS, &email);
    let user = person_id_for_user(NS, "u7");
    let merged: Option<Uuid> =
        sqlx::query_scalar("SELECT merged_into FROM analytics.person WHERE person_id = $1")
            .bind(email_person)
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert_eq!(merged, Some(user));
    // The device linked to the email person now points at the user.
    assert_eq!(fx.link_target("a5").await, Some(user));
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person_merge")
            .await,
        1
    );
    // Flat in ClickHouse too: the anonymous person and the email person both resolve in one hop.
    fx.w.handle
        .execute(&format!(
            "SYSTEM RELOAD DICTIONARY `{}`.person_overrides_dict",
            fx.w.db
        ))
        .await
        .unwrap();
    for old in [person_id_for_anonymous(NS, "a5"), email_person] {
        let sql = format!(
            "SELECT toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(toUUID('{old}')), toUUID('{old}')))",
            db = fx.w.db
        );
        let got: Vec<String> = fx.ch(&sql).await;
        assert_eq!(got, [user.to_string()]);
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn exempt_denied_and_bot_events_are_ignored() {
    let Some(fx) = Fx::new("identity_filters").await else {
        return;
    };
    let mut exempt = ev(1, "$identify", "a1", "u1", DAY);
    exempt.consent_analytics = CONSENT_EXEMPT;
    let mut denied = ev(2, "$identify", "a2", "u2", DAY);
    denied.consent_analytics = CONSENT_DENIED;
    let mut bot = ev(3, "$identify", "a3", "u3", DAY);
    bot.is_bot = 1;
    let fine = ev(4, "$identify", "a4", "u4", DAY);
    fx.events(&[exempt, denied, bot, fine]).await;
    fx.run().await;
    let linked: Vec<String> =
        sqlx::query_scalar("SELECT anonymous_id FROM analytics.identity_link ORDER BY 1")
            .fetch_all(fx.pg())
            .await
            .unwrap();
    assert_eq!(linked, ["a4"]);
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person").await,
        1
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn personal_traits_stay_in_postgres_and_clickhouse_gets_digests_only() {
    let Some(fx) = Fx::new("identity_pii").await else {
        return;
    };
    fx.events(&[ev(1, "$identify", "a1", "u1", DAY)]).await;
    fx.traits(&[pii(
        10,
        "u1",
        "a1",
        &json!({"email": " Ada@Acme.Example ", "name": "Ada Lovelace", "plan": "team",
                "phone": "+1 555 0100"}),
    )])
    .await;
    fx.run().await;
    let (email, name, domain, traits): (String, String, String, Value) = sqlx::query_as(
        "SELECT email, name, email_domain, traits FROM analytics.person WHERE user_id = 'u1'",
    )
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(
        (email.as_str(), name.as_str(), domain.as_str()),
        ("ada@acme.example", "Ada Lovelace", "acme.example")
    );
    assert_eq!(traits, json!({"plan": "team"}));

    // ClickHouse: the domain, a SHA-256 and an HMAC, and no personal value anywhere in the row.
    let rows: Vec<(String, String)> = fx
        .ch("SELECT email_domain, toJSONString(properties) FROM {db}.persons WHERE user_id = 'u1'")
        .await;
    assert_eq!(
        rows,
        [("acme.example".to_owned(), "{\"plan\":\"team\"}".to_owned())]
    );
    let sha = wrapt_analytics::id_hash(TombstoneKind::Email, "ada@acme.example");
    let sha_hex: String = sha.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        fx.ch_count(&format!(
            "SELECT count() FROM {{db}}.persons WHERE toString(email_sha256) = '{sha_hex}'
               AND match(toString(email_hmac), '^[0-9a-f]{{64}}$') AND toString(email_hmac) != '{sha_hex}'"
        ))
        .await,
        1
    );
    for table in [
        "persons",
        "identity_links",
        "person_overrides",
        "accounts",
        "account_members",
    ] {
        let leaks = fx
            .ch_count(&format!(
                "SELECT count() FROM {{db}}.{table} WHERE positionCaseInsensitive(toJSONString(tuple(*)), 'ada@') > 0
                    OR positionCaseInsensitive(toJSONString(tuple(*)), 'lovelace') > 0"
            ))
            .await;
        assert_eq!(leaks, 0, "{table} holds personal data");
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn nested_personal_traits_never_reach_clickhouse() {
    let Some(fx) = Fx::new("identity_nested_pii").await else {
        return;
    };
    fx.events(&[ev(1, "$identify", "a1", "u1", DAY)]).await;
    fx.traits(&[pii(
        10,
        "u1",
        "a1",
        &json!({"plan": "team",
                "profile": {"email": "ada@shop.example", "name": "Ada Nested", "tier": "gold"},
                "contacts": ["ada@shop.example", "keep"],
                "people": [{"first_name": "Adanested", "role": "admin"}]}),
    )])
    .await;
    fx.run().await;
    let rows: Vec<String> = fx
        .ch("SELECT toJSONString(properties) FROM {db}.persons WHERE user_id = 'u1'")
        .await;
    assert_eq!(rows.len(), 1);
    let props: Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(
        props,
        json!({"plan": "team", "profile": {"tier": "gold"}, "contacts": ["keep"],
               "people": [{"role": "admin"}]})
    );
    for needle in ["ada@shop", "nested"] {
        assert!(!rows[0].to_lowercase().contains(needle), "{}", rows[0]);
    }
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_unset_pepper_leaves_the_hmac_empty() {
    let Some(fx) = Fx::new("identity_no_pepper").await else {
        return;
    };
    fx.events(&[ev(1, "$identify", "a1", "u1", DAY)]).await;
    fx.traits(&[pii(10, "u1", "a1", &json!({"email": "ada@acme.example"}))])
        .await;
    run_identity(&fx.deps(None), &fx.cx).await.unwrap();
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.persons WHERE empty(toString(email_hmac)) AND NOT empty(toString(email_sha256))")
            .await,
        1
    );
    fx.w.cleanup().await;
}

// -- B2: the erasure guard -------------------------------------------------------------

#[tokio::test]
async fn after_an_erasure_a_replay_and_a_queued_trait_row_recreate_nothing() {
    let Some(fx) = Fx::new("identity_erased_replay").await else {
        return;
    };
    // The subject: u1 with device a1; another person u2 stays untouched.
    fx.events(&[
        ev(1, "$identify", "a1", "u1", DAY),
        ev(2, "$identify", "a2", "u2", DAY),
    ])
    .await;
    fx.run().await;
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person").await,
        2
    );

    // An erasure: tombstones first, then the identity rows go (run 3's `erase` does this).
    for (kind, id) in [
        (TombstoneKind::UserId, "u1"),
        (TombstoneKind::AnonymousId, "a1"),
        (TombstoneKind::Email, "ada@acme.example"),
    ] {
        fx.tombstone(kind, if kind == TombstoneKind::Email { "" } else { NS }, id)
            .await;
    }
    sqlx::query("DELETE FROM analytics.identity_link WHERE anonymous_id = 'a1'")
        .execute(fx.pg())
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.person WHERE user_id = 'u1'")
        .execute(fx.pg())
        .await
        .unwrap();

    // The overlap window is read again, and a trait row for the erased subject is queued.
    fx.traits(&[pii(
        11,
        "u1",
        "a1",
        &json!({"email": "ada@acme.example", "plan": "team"}),
    )])
    .await;
    fx.events(&[ev(3, "$identify", "a1", "u1", DAY)]).await;
    let report = fx.run().await;
    assert!(report.skipped_erased >= 2, "{report:?}");
    assert_eq!(fx.link_target("a1").await, None);
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person WHERE user_id = 'u1'")
            .await,
        0
    );
    // u2 was not affected.
    assert_eq!(
        fx.link_target("a2").await,
        Some(person_id_for_user(NS, "u2"))
    );

    // A trait row that only carries the erased email (another user id) is skipped too.
    fx.traits(&[pii(12, "u9", "a9", &json!({"email": "Ada@Acme.Example"}))])
        .await;
    fx.run().await;
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person WHERE user_id = 'u9'")
            .await,
        0
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn the_platform_privacy_tombstones_of_an_email_and_a_visitor_id_stop_re_ingestion() {
    let Some(fx) = Fx::new("identity_platform_tombstones").await else {
        return;
    };
    let pepper = wrapt_privacy::config::DEV_PEPPER;
    for (kind, value) in [
        (IdentifierKind::Email, "grace@acme.example"),
        (IdentifierKind::VisitorId, "a-erased"),
    ] {
        let hash = wrapt_privacy::tombstone::hash(pepper, kind, value);
        sqlx::query(
            "INSERT INTO privacy.tombstone (id_hash, kind, erased_at) VALUES ($1, $2, now())",
        )
        .bind(hash.to_vec())
        .bind(kind.as_str())
        .execute(fx.pg())
        .await
        .unwrap();
    }
    fx.events(&[
        ev(1, "$identify", "a-erased", "u1", DAY),
        ev(2, "$identify", "a-fine", "u2", DAY),
    ])
    .await;
    fx.traits(&[pii(10, "u3", "a3", &json!({"email": "grace@acme.example"}))])
        .await;
    let report = fx.run().await;
    assert_eq!(report.skipped_erased, 2);
    assert_eq!(fx.link_target("a-erased").await, None);
    assert_eq!(
        fx.link_target("a-fine").await,
        Some(person_id_for_user(NS, "u2"))
    );
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person WHERE user_id = 'u3'")
            .await,
        0
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn a_platform_user_id_tombstone_stops_re_ingestion_without_a_local_tombstone() {
    let Some(fx) = Fx::new("identity_platform_user_tombstone").await else {
        return;
    };
    // A Wrapt user erased through C15; the local analytics tombstone has expired (none here).
    let erased = "0190b0a1-0000-7000-8000-0000000000e1";
    let fine = "0190b0a1-0000-7000-8000-0000000000f2";
    let hash = wrapt_privacy::tombstone::hash(
        wrapt_privacy::config::DEV_PEPPER,
        IdentifierKind::UserId,
        erased,
    );
    sqlx::query("INSERT INTO privacy.tombstone (id_hash, kind, erased_at) VALUES ($1, $2, now())")
        .bind(hash.to_vec())
        .bind(IdentifierKind::UserId.as_str())
        .execute(fx.pg())
        .await
        .unwrap();
    fx.events(&[
        ev(1, "$identify", "a-erased", erased, DAY),
        ev(2, "$identify", "a-fine", fine, DAY),
    ])
    .await;
    fx.traits(&[
        pii(10, erased, "a-erased", &json!({"plan": "team"})),
        pii(11, fine, "a-fine", &json!({"plan": "team"})),
    ])
    .await;
    let report = fx.run().await;
    assert_eq!(report.skipped_erased, 2, "{report:?}");
    assert_eq!(fx.link_target("a-erased").await, None);
    let people: i64 =
        sqlx::query_scalar("SELECT count(*) FROM analytics.person WHERE user_id = $1")
            .bind(erased)
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert_eq!(people, 0);
    assert_eq!(
        fx.ch_count(&format!(
            "SELECT count() FROM {{db}}.persons WHERE user_id = '{erased}'"
        ))
        .await,
        0
    );
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.identity_links WHERE anonymous_id = 'a-erased'")
            .await,
        0
    );
    // A user that was not erased is processed as before.
    assert_eq!(
        fx.link_target("a-fine").await,
        Some(person_id_for_user(NS, fine))
    );
    assert_eq!(
        fx.ch_count(&format!(
            "SELECT count() FROM {{db}}.persons WHERE user_id = '{fine}'"
        ))
        .await,
        1
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_identity_upsert_racing_an_erasure_waits_for_it_and_sees_the_tombstone() {
    let Some(fx) = Fx::new("identity_race").await else {
        return;
    };
    fx.events(&[ev(1, "$identify", "a1", "u1", DAY)]).await;
    // The erasure transaction holds the namespace lock and writes the tombstone, not yet committed.
    let mut erasure = fx.pg().begin().await.unwrap();
    lock_namespaces(&mut erasure, [NS]).await.unwrap();
    insert_tombstone(
        &mut erasure,
        TombstoneKind::UserId,
        NS,
        "u1",
        fx.w.t.clock.now(),
    )
    .await
    .unwrap();

    let deps = fx.deps(None);
    let clock = fx.w.t.clock.clone();
    let job = tokio::spawn(async move {
        let cx = Ctx::system("identity-race", clock);
        run_identity(&deps, &cx).await.unwrap()
    });
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !job.is_finished(),
        "the upsert must wait for the erasure's lock"
    );
    erasure.commit().await.unwrap();
    let report = job.await.unwrap();
    assert_eq!(report.skipped_erased, 1);
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person").await,
        0
    );
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.identity_link")
            .await,
        0
    );
    fx.w.cleanup().await;
}

#[tokio::test]
async fn an_upsert_that_wins_the_lock_is_erased_by_the_erasure_that_follows() {
    let Some(fx) = Fx::new("identity_race_first").await else {
        return;
    };
    fx.events(&[ev(1, "$identify", "a1", "u1", DAY)]).await;
    fx.run().await;
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person").await,
        1
    );
    // The erasure transaction takes the same lock after the upsert committed and removes it.
    let mut erasure = fx.pg().begin().await.unwrap();
    lock_namespaces(&mut erasure, [NS]).await.unwrap();
    sqlx::query("DELETE FROM analytics.identity_link")
        .execute(&mut *erasure)
        .await
        .unwrap();
    sqlx::query("DELETE FROM analytics.person")
        .execute(&mut *erasure)
        .await
        .unwrap();
    insert_tombstone(
        &mut erasure,
        TombstoneKind::UserId,
        NS,
        "u1",
        fx.w.t.clock.now(),
    )
    .await
    .unwrap();
    erasure.commit().await.unwrap();
    fx.run().await;
    assert_eq!(
        fx.scalar_i64("SELECT count(*) FROM analytics.person").await,
        0
    );
    fx.w.cleanup().await;
}

// -- B2: activity ---------------------------------------------------------------------

#[tokio::test]
async fn the_daily_step_records_the_latest_event_per_user_and_linked_anonymous_id() {
    let Some(fx) = Fx::new("identity_activity").await else {
        return;
    };
    fx.w.now("2026-10-27T10:00:00Z");
    fx.events(&[
        ev(1, "$identify", "a1", "u1", "2026-10-26T15:00:00Z"),
        ev(2, "$pageview", "a1", "", "2026-10-26T18:00:00Z"),
        ev(3, "$pageview", "a1", "", "2026-10-26T12:00:00Z"),
        // Today is not finished: not recorded yet.
        ev(4, "$pageview", "a1", "", "2026-10-27T09:00:00Z"),
    ])
    .await;
    let report = fx.run().await;
    assert_eq!(report.activity_days, 1);
    let (person, link): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT (SELECT to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI') FROM analytics.person WHERE user_id = 'u1'),
                (SELECT to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI') FROM analytics.identity_link WHERE anonymous_id = 'a1')",
    )
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(person.as_deref(), Some("2026-10-26T18:00"));
    assert_eq!(link.as_deref(), Some("2026-10-26T18:00"));

    // The same day is not recorded twice; two missed days are caught up.
    assert_eq!(fx.run().await.activity_days, 0);
    fx.events(&[ev(5, "$pageview", "a1", "", "2026-10-29T08:30:00Z")])
        .await;
    fx.w.now("2026-10-30T01:00:00Z");
    let report = fx.run().await;
    assert_eq!(report.activity_days, 3, "27, 28 and 29 October");
    let link: String = sqlx::query_scalar(
        "SELECT to_char(last_seen_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI') FROM analytics.identity_link WHERE anonymous_id = 'a1'",
    )
    .fetch_one(fx.pg())
    .await
    .unwrap();
    assert_eq!(link, "2026-10-29T08:30");
    fx.w.cleanup().await;
}

// -- B2: versions, repair, dictionary --------------------------------------------------------------

#[tokio::test]
async fn rows_committed_but_not_pushed_reach_clickhouse_on_the_next_run_and_resolve_in_the_dictionary()
 {
    let Some(fx) = Fx::new("identity_dictionary").await else {
        return;
    };
    // A person and a link committed to Postgres by a run whose push failed.
    seed_graph(&fx).await;
    let report = fx.run().await;
    assert!(report.pushed.links >= 3, "{report:?}");
    fx.w.handle
        .execute(&format!(
            "SYSTEM RELOAD DICTIONARY `{}`.person_overrides_dict",
            fx.w.db
        ))
        .await
        .unwrap();
    let anon = person_id_for_anonymous(NS, "a1");
    let sql = format!(
        "SELECT toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(toUUID('{anon}')), toUUID('{anon}')))",
        db = fx.w.db
    );
    assert_eq!(
        fx.ch::<String>(&sql).await,
        [person_id_for_user(NS, "u1").to_string()]
    );
    // The same anonymous id in the other namespace resolves to that namespace's person.
    let other = person_id_for_anonymous(OTHER, "a1");
    let sql = format!(
        "SELECT toString(dictGetOrDefault('{db}.person_overrides_dict', 'person_id', tuple(toUUID('{other}')), toUUID('{other}')))",
        db = fx.w.db
    );
    assert_eq!(
        fx.ch::<String>(&sql).await,
        [person_id_for_user(OTHER, "u1").to_string()]
    );
    // Versions are the sequences, and a second run pushes nothing.
    let mismatched = fx
        .ch_count("SELECT count() FROM {db}.identity_links WHERE version = 0")
        .await;
    assert_eq!(mismatched, 0);
    let before = fx
        .ch_count("SELECT count() FROM {db}.person_overrides")
        .await;
    assert_eq!(fx.run().await.pushed.overrides, 0);
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.person_overrides")
            .await,
        before
    );
    fx.w.cleanup().await;
}

// -- B2: accounts and their events -----------------------------------------------------------------

fn group(n: u128, user: &str, account: &str, traits: &Value, at: &str) -> EventRow {
    let mut e = ev(n, "$groupidentify", "", user, at);
    e.account_id = account.into();
    e.properties = json!({"traits": traits}).to_string();
    e
}

async fn account_events(fx: &Fx) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT type, payload FROM events.outbox WHERE type LIKE 'product.account.%' ORDER BY feed_seq NULLS LAST, occurred_at, id",
    )
    .fetch_all(fx.pg())
    .await
    .unwrap()
}

fn assert_schema(event_type: &str, payload: &Value) {
    let text = match event_type {
        "product.account.created" => {
            include_str!("../../../../../docs/events/product.account.created.v1.json")
        }
        "product.account.updated" => {
            include_str!("../../../../../docs/events/product.account.updated.v1.json")
        }
        other => panic!("unexpected event {other}"),
    };
    let schema: Value = serde_json::from_str(text).unwrap();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(
        validator.is_valid(payload),
        "{payload} does not match {event_type}"
    );
}

#[tokio::test]
async fn a_group_creates_the_account_and_membership_and_emits_the_account_events() {
    let Some(fx) = Fx::new("identity_accounts").await else {
        return;
    };
    fx.events(&[group(
        1,
        "u1",
        "acct-1",
        &json!({"name": "Acme Inc", "stripe_customer_id": "cus_FICTIONAL1",
                "billing_source": "toucan", "is_admin": true, "seats": 5}),
        DAY,
    )])
    .await;
    let report = fx.run().await;
    assert_eq!((report.accounts_created, report.accounts_updated), (1, 0));
    let (name, traits): (String, Value) =
        sqlx::query_as("SELECT name, traits FROM analytics.account WHERE account_id = 'acct-1'")
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert_eq!(name, "Acme Inc");
    assert_eq!(
        traits,
        json!({"stripe_customer_id": "cus_FICTIONAL1", "billing_source": "toucan", "seats": 5})
    );
    let (is_admin,): (bool,) =
        sqlx::query_as("SELECT is_admin FROM analytics.account_member WHERE account_id = 'acct-1'")
            .fetch_one(fx.pg())
            .await
            .unwrap();
    assert!(is_admin);
    assert_eq!(
        fx.ch_count(
            "SELECT count() FROM {db}.accounts WHERE account_id = 'acct-1' AND name = 'Acme Inc'"
        )
        .await,
        1
    );
    assert_eq!(
        fx.ch_count("SELECT count() FROM {db}.account_members WHERE account_id = 'acct-1'")
            .await,
        1
    );

    // The member's email arrives later: the account is updated with the domain.
    fx.traits(&[pii(10, "u1", "", &json!({"email": "ada@acme.example"}))])
        .await;
    let report = fx.run().await;
    assert_eq!(report.accounts_updated, 1);
    // A replay emits nothing more.
    let report = fx.run().await;
    assert_eq!((report.accounts_created, report.accounts_updated), (0, 0));

    let events = account_events(&fx).await;
    assert_eq!(
        events.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(),
        ["product.account.created", "product.account.updated"]
    );
    for (kind, payload) in &events {
        assert_schema(kind, payload);
        assert_eq!(payload["account_id"], "acct-1");
        assert_eq!(payload["stripe_customer_id"], "cus_FICTIONAL1");
        assert_eq!(payload["billing_source"], "toucan");
    }
    assert_eq!(
        events[0].1["members"],
        json!([{"email_domain": "", "is_admin": true}])
    );
    assert_eq!(
        events[1].1["members"],
        json!([{"email_domain": "acme.example", "is_admin": true}])
    );
    // The payload carries domains, never an address.
    assert!(!events.iter().any(|e| e.1.to_string().contains("ada@")));
    fx.w.cleanup().await;
}
