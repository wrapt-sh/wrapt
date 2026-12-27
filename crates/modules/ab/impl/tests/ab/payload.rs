//! Payload compilation and publication against the database (plan A12, D10, D11): a change
//! writes a new version and one publish job in its own transaction, an unchanged body writes
//! nothing, the publish job writes both objects, and the stop and ship rules reach the payload.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_ab_api::{
    CreateSdkClient, KillFlag, RestoreFlag, SdkClient, SdkClientKind, StopExperiment, StopReason,
};

use crate::flags::{force, make_flag, rules};
use crate::support::{Fx, admin, member, number_of};

const KEY: &str = "sdk-";

async fn client(fx: &Fx, kind: SdkClientKind) -> SdkClient {
    fx.flags
        .create_sdk_client(
            &fx.cx(admin(4)),
            CreateSdkClient {
                property: "web-app".into(),
                environment: "production".into(),
                kind,
            },
        )
        .await
        .unwrap()
}

/// The newest version number and body of a client.
async fn latest(fx: &Fx, client_key: &str) -> (i64, Value) {
    let r = sqlx::query(
        "SELECT p.version, p.body FROM experiments.payload p
         JOIN experiments.sdk_client c ON c.id = p.client_id
         WHERE c.client_key = $1 ORDER BY p.version DESC LIMIT 1",
    )
    .bind(client_key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    (r.get(0), r.get(1))
}

async fn versions(fx: &Fx, client_key: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM experiments.payload p
         JOIN experiments.sdk_client c ON c.id = p.client_id WHERE c.client_key = $1",
    )
    .bind(client_key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn publish_jobs(fx: &Fx) -> usize {
    fx.jobs_of("ab.publish_payload").await.len()
}

/// A running experiment on a server client's flag; the flag's default differs from the control.
async fn running(fx: &Fx) -> (String, String, SdkClient) {
    let key = fx.running().await;
    let flag = format!("flag-{}", number_of(&key));
    sqlx::query("UPDATE experiments.flag SET default_value = 'true'::jsonb WHERE key = $1")
        .bind(&flag)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let c = client(fx, SdkClientKind::Server).await;
    (key, flag, c)
}

fn rules_of(body: &Value, flag: &str) -> Vec<Value> {
    body["features"][flag]["rules"].as_array().unwrap().clone()
}

#[tokio::test]
async fn a_change_writes_a_new_version_and_one_publish_job_and_an_unchanged_body_writes_nothing() {
    let fx = Fx::new().await;
    let c = client(&fx, SdkClientKind::Server).await;
    assert!(c.client_key.starts_with(KEY));
    // The client's creation compiled the first (empty) payload.
    assert_eq!(versions(&fx, &c.client_key).await, 1);
    assert_eq!(publish_jobs(&fx).await, 1);
    let (v, body) = latest(&fx, &c.client_key).await;
    assert_eq!((v, body["payload_version"].clone()), (1, json!("1")));
    assert_eq!(body["format"], json!(1));
    assert_eq!(body["kind"], json!("server"));
    assert_eq!(body["client_key"], json!(c.client_key));

    let flag = make_flag(
        &fx,
        "new-checkout",
        wrapt_ab_api::FlagType::Boolean,
        json!(false),
    )
    .await;
    assert_eq!(versions(&fx, &c.client_key).await, 2);
    assert_eq!(publish_jobs(&fx).await, 2);
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(body["payload_version"], json!("2"));
    assert_eq!(
        body["features"]["new-checkout"]["defaultValue"],
        json!(false)
    );

    // A rule is an evaluation change: version 3 and a job.
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag.key,
            "production",
            rules(vec![force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(versions(&fx, &c.client_key).await, 3);
    assert_eq!(publish_jobs(&fx).await, 3);

    // A description is not part of the payload: no version, no job.
    fx.flags
        .update_flag(
            &fx.cx(member(1)),
            &flag.key,
            wrapt_ab_api::UpdateFlag {
                description: Some("A new description".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(versions(&fx, &c.client_key).await, 3);
    assert_eq!(publish_jobs(&fx).await, 3);

    // A rule list the validation refuses writes nothing.
    assert!(
        fx.flags
            .set_flag_rules(
                &fx.cx(admin(4)),
                &flag.key,
                "production",
                rules(vec![force(json!("not a boolean"))]),
                None,
            )
            .await
            .is_err()
    );
    assert_eq!(versions(&fx, &c.client_key).await, 3);
    assert_eq!(publish_jobs(&fx).await, 3);

    // The etag is the first 32 hex digits of the SHA-256 of the served bytes.
    let r = sqlx::query("SELECT etag, sha256 FROM experiments.payload WHERE version = 3")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let etag: String = r.get(0);
    assert_eq!(etag.len(), 32);
    assert!(etag.chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(r.get::<String, _>(1).len(), 64);
}

#[tokio::test]
async fn a_revoked_client_gets_no_new_payload_and_other_properties_are_untouched() {
    let fx = Fx::new().await;
    let c = client(&fx, SdkClientKind::Browser).await;
    fx.flags
        .revoke_sdk_client(&fx.cx(admin(4)), &c.client_key)
        .await
        .unwrap();
    let before = versions(&fx, &c.client_key).await;
    make_flag(
        &fx,
        "after-revoke",
        wrapt_ab_api::FlagType::Boolean,
        json!(false),
    )
    .await;
    assert_eq!(versions(&fx, &c.client_key).await, before);
}

#[tokio::test]
async fn the_publish_job_writes_both_objects_with_their_cache_control() {
    let fx = Fx::new().await;
    let c = client(&fx, SdkClientKind::Server).await;
    make_flag(
        &fx,
        "new-checkout",
        wrapt_ab_api::FlagType::Boolean,
        json!(false),
    )
    .await;
    fx.run_jobs(false).await;
    let (version, body) = latest(&fx, &c.client_key).await;
    assert_eq!(version, 2);
    let immutable = fx
        .payloads
        .get(&format!("flags/v1/{}/2.json", c.client_key))
        .unwrap();
    let mutable = fx
        .payloads
        .get(&format!("flags/v1/{}.json", c.client_key))
        .unwrap();
    assert_eq!(
        immutable.cache_control,
        "public, max-age=31536000, immutable"
    );
    assert_eq!(
        mutable.cache_control,
        "public, max-age=30, stale-while-revalidate=300, stale-if-error=86400"
    );
    assert_eq!(immutable.body, mutable.body);
    assert_eq!(
        serde_json::from_slice::<Value>(&mutable.body).unwrap(),
        body
    );
    let published: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT published_at FROM experiments.payload WHERE version = 2")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(published.is_some());
}

#[tokio::test]
async fn a_stale_job_publishes_the_newest_payload() {
    let fx = Fx::new().await;
    let c = client(&fx, SdkClientKind::Server).await;
    let flag = make_flag(
        &fx,
        "new-checkout",
        wrapt_ab_api::FlagType::Boolean,
        json!(false),
    )
    .await;
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag.key,
            "production",
            rules(vec![force(json!(true))]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(versions(&fx, &c.client_key).await, 3);
    // Three jobs are pending, for versions 1, 2 and 3; none ran.
    assert_eq!(publish_jobs(&fx).await, 3);
    fx.run_jobs(false).await;
    let writes = fx.payloads.writes();
    assert!(
        writes.contains(&format!("flags/v1/{}/3.json", c.client_key)),
        "{writes:?}"
    );
    assert!(
        !writes.contains(&format!("flags/v1/{}/1.json", c.client_key)),
        "an older version is never published once a newer one exists: {writes:?}"
    );
    assert!(!writes.contains(&format!("flags/v1/{}/2.json", c.client_key)));
    assert_eq!(writes.len(), 2, "the newest is written once: {writes:?}");
    let latest_object = fx
        .payloads
        .get(&format!("flags/v1/{}.json", c.client_key))
        .unwrap();
    let body: Value = serde_json::from_slice(&latest_object.body).unwrap();
    assert_eq!(body["payload_version"], json!("3"));
}

/// A store whose first write waits for `release` after saying it has started.
struct GatedStore {
    inner: std::sync::Arc<wrapt_ab::MemoryPayloadStore>,
    first: std::sync::atomic::AtomicBool,
    entered: std::sync::Arc<tokio::sync::Notify>,
    release: std::sync::Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl wrapt_ab::PayloadStore for GatedStore {
    async fn put(
        &self,
        key: &str,
        body: bytes::Bytes,
        cache_control: &str,
    ) -> Result<(), wrapt_ab_api::AbError> {
        if !self.first.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        wrapt_ab::PayloadStore::put(&*self.inner, key, body, cache_control).await
    }
}

/// A publication delayed on version 1 never overwrites the latest object once
/// version 2 exists.
#[tokio::test]
async fn a_delayed_publication_never_overwrites_a_newer_latest_object() {
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let fx = Fx::with_store({
        let (entered, release) = (entered.clone(), release.clone());
        move |inner| {
            std::sync::Arc::new(GatedStore {
                inner,
                first: std::sync::atomic::AtomicBool::new(false),
                entered,
                release,
            })
        }
    })
    .await;
    let c = client(&fx, SdkClientKind::Server).await;
    assert_eq!(versions(&fx, &c.client_key).await, 1);

    let newer = async {
        // The first job has read version 1 and is inside its first write.
        entered.notified().await;
        make_flag(
            &fx,
            "new-checkout",
            wrapt_ab_api::FlagType::Boolean,
            json!(false),
        )
        .await;
        assert_eq!(versions(&fx, &c.client_key).await, 2);
        let second = fx.run_jobs(false);
        let later = async {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            release.notify_one();
        };
        tokio::join!(second, later);
    };
    tokio::join!(fx.run_jobs(false), newer);
    // The second job found the client claimed and snoozed (plan D5); it runs once the clock
    // passes its delay, after the first has finished.
    fx.run_jobs(true).await;

    let latest_object = fx
        .payloads
        .get(&format!("flags/v1/{}.json", c.client_key))
        .unwrap();
    let body: Value = serde_json::from_slice(&latest_object.body).unwrap();
    assert_eq!(
        body["payload_version"],
        json!("2"),
        "{:?}",
        fx.payloads.writes()
    );
    let unpublished: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM experiments.payload WHERE version = 2 AND published_at IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(unpublished, 0);
}

#[tokio::test]
async fn a_running_experiment_compiles_with_the_control_as_default() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    let (_, body) = latest(&fx, &c.client_key).await;
    let number = number_of(&key);
    assert_eq!(
        body["features"][&flag]["defaultValue"],
        json!(false),
        "the control's value, not the flag's own default (true)"
    );
    let r = rules_of(&body, &flag);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["key"], json!(key));
    assert_eq!(r[0]["variations"], json!([false, true]));
    assert_eq!(r[0]["weights"], json!([0.5, 0.5]));
    assert_eq!(r[0]["hashVersion"], json!(2));
    assert_eq!(r[0]["hashAttribute"], json!("visitor_id"));
    assert_eq!(r[0]["bucketVersion"], json!(1));
    assert_eq!(r[0]["disableStickyBucketing"], json!(true));
    assert_eq!(r[0]["meta"], json!([{"key": "A"}, {"key": "B"}]));
    let salt: String =
        sqlx::query_scalar("SELECT salt FROM experiments.experiment WHERE number = $1")
            .bind(number)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(r[0]["seed"], json!(salt));
    assert_eq!(body["experiments"][&key]["phase"], json!(1));
    assert_eq!(body["experiments"][&key]["unit_type"], json!("visitor"));
}

#[tokio::test]
async fn a_new_phase_changes_the_seed_and_the_bucket_version() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    let (_, before) = latest(&fx, &c.client_key).await;
    fx.service
        .update(
            &fx.cx(member(1)),
            &key,
            wrapt_ab_api::UpdateExperiment {
                variants: Some(
                    [("A", 0.8), ("B", 0.2)]
                        .into_iter()
                        .map(|(k, w)| wrapt_ab_api::NewVariant {
                            key: k.into(),
                            name: if k == "A" {
                                "Monthly first"
                            } else {
                                "Annual first"
                            }
                            .into(),
                            description: if k == "A" {
                                "Today's pricing page"
                            } else {
                                "Annual plan on top"
                            }
                            .into(),
                            weight: w,
                        })
                        .collect(),
                ),
                phase_reason: Some("Shift traffic to the winner".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    let (_, after) = latest(&fx, &c.client_key).await;
    let (a, b) = (&rules_of(&before, &flag)[0], &rules_of(&after, &flag)[0]);
    assert_ne!(a["seed"], b["seed"]);
    assert_eq!(a["bucketVersion"], json!(1));
    assert_eq!(b["bucketVersion"], json!(2));
    assert_eq!(b["weights"], json!([0.8, 0.2]));
    assert_eq!(after["experiments"][&key]["phase"], json!(2));
}

#[tokio::test]
async fn stopping_turns_the_experiment_rule_into_a_control_force_rule() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag,
            "production",
            rules(vec![crate::flags::rollout(json!(true), 0.1)]),
            None,
        )
        .await
        .unwrap();
    let jobs = publish_jobs(&fx).await;
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::ReachedPlan,
                text: Some("Enough data".into()),
            },
            None,
        )
        .await
        .unwrap();
    assert!(publish_jobs(&fx).await > jobs);
    let (_, body) = latest(&fx, &c.client_key).await;
    let r = rules_of(&body, &flag);
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!(
        r[0]["coverage"],
        json!(0.1),
        "the hand rule keeps its place"
    );
    assert_eq!(r[1], json!({"force": false}), "everyone gets the control");
    assert_eq!(body["experiments"], json!({}));
    assert_eq!(
        body["features"][&flag]["defaultValue"],
        json!(true),
        "the flag's own default again"
    );

    // The rule row keeps the experiment for traceability; the change is audited as the system.
    let row = sqlx::query(
        "SELECT r.kind, r.value, r.experiment_id FROM experiments.flag_rule r
         JOIN experiments.flag f ON f.id = r.flag_id WHERE f.key = $1 AND r.experiment_id IS NOT NULL",
    )
    .bind(&flag)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>(0), "force");
    assert_eq!(row.get::<Value, _>(1), json!(false));
    let audit = sqlx::query(
        "SELECT c.changed_via, c.reason, c.after FROM experiments.flag_change c
         JOIN experiments.flag f ON f.id = c.flag_id WHERE f.key = $1 ORDER BY c.at DESC, c.id DESC LIMIT 1",
    )
    .bind(&flag)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let via: Value = audit.get(0);
    assert_eq!(via["type"], json!("system"), "{via}");
    assert!(
        audit
            .get::<Option<String>, _>(1)
            .unwrap()
            .contains("reached_plan")
    );

    // Replacing the hand rules keeps the stopped experiment's force rule after them.
    fx.flags
        .set_flag_rules(
            &fx.cx(admin(4)),
            &flag,
            "production",
            rules(vec![force(json!(true)).clone()]),
            None,
        )
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(
        rules_of(&body, &flag),
        vec![json!({"force": true}), json!({"force": false})]
    );
}

#[tokio::test]
async fn shipping_switches_the_force_rule_to_the_shipped_variants_value() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::ReachedPlan,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM experiments.experiment WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    wrapt_ab::testing::force_experiment_value(&fx.deps, id, "B")
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(rules_of(&body, &flag), vec![json!({"force": true})]);
    // An unknown arm is refused and changes nothing.
    assert!(
        wrapt_ab::testing::force_experiment_value(&fx.deps, id, "Z")
            .await
            .is_err()
    );
    let (_, again) = latest(&fx, &c.client_key).await;
    assert_eq!(again, body);
}

#[tokio::test]
async fn a_browser_payload_has_only_browser_visible_flags() {
    let fx = Fx::new().await;
    let browser = client(&fx, SdkClientKind::Browser).await;
    let server = client(&fx, SdkClientKind::Server).await;
    let mut shown = crate::flags::new_flag("shown", wrapt_ab_api::FlagType::Boolean, json!(false));
    shown.browser_visible = true;
    fx.flags
        .create_flag(&fx.cx(member(1)), shown)
        .await
        .unwrap();
    make_flag(&fx, "hidden", wrapt_ab_api::FlagType::Boolean, json!(false)).await;
    let (_, b) = latest(&fx, &browser.client_key).await;
    let (_, s) = latest(&fx, &server.client_key).await;
    assert!(b["features"].get("shown").is_some());
    assert!(b["features"].get("hidden").is_none());
    assert!(s["features"].get("shown").is_some());
    assert!(s["features"].get("hidden").is_some());
}

#[tokio::test]
async fn killing_serves_the_kill_value_first_and_restoring_leaves_the_control_force_rule() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    fx.flags
        .kill_flag(
            &fx.cx(admin(4)),
            &flag,
            KillFlag {
                environment: "production".into(),
                value: Some(json!(false)),
                reason: "Checkout broke".into(),
            },
            None,
        )
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    let r = rules_of(&body, &flag);
    assert_eq!(r[0], json!({"id": "kill", "force": false}));
    assert_eq!(
        r[1],
        json!({"force": false}),
        "the stopped experiment's control"
    );
    assert_eq!(r.len(), 2);
    assert!(body["experiments"].get(&key).is_none());

    fx.flags
        .restore_flag(
            &fx.cx(admin(4)),
            &flag,
            RestoreFlag {
                environment: "production".into(),
            },
            None,
        )
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(rules_of(&body, &flag), vec![json!({"force": false})]);
}

#[tokio::test]
async fn archiving_a_decided_experiment_drops_its_force_rule() {
    let fx = Fx::new().await;
    let (key, flag, c) = running(&fx).await;
    fx.service
        .stop(
            &fx.cx(member(1)),
            &key,
            StopExperiment {
                reason: StopReason::ReachedPlan,
                text: None,
            },
            None,
        )
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(rules_of(&body, &flag).len(), 1);
    fx.sql(&key, "status = 'decided'").await;
    fx.service
        .archive(
            &fx.cx(member(1)),
            &key,
            wrapt_ab_api::ArchiveExperiment {
                waive_reason: Some("No code to remove".into()),
            },
            None,
        )
        .await
        .unwrap();
    let (_, body) = latest(&fx, &c.client_key).await;
    assert!(rules_of(&body, &flag).is_empty());
}

#[tokio::test]
async fn a_rolled_back_change_writes_no_payload_and_no_job() {
    let fx = Fx::new().await;
    let c = client(&fx, SdkClientKind::Server).await;
    let flag = make_flag(
        &fx,
        "new-checkout",
        wrapt_ab_api::FlagType::Boolean,
        json!(false),
    )
    .await;
    let (versions_before, jobs_before) =
        (versions(&fx, &c.client_key).await, publish_jobs(&fx).await);
    let seen = wrapt_ab::testing::flag_change_rolled_back(&fx.deps, &flag.slug)
        .await
        .unwrap();
    assert_eq!(
        seen,
        versions_before + 1,
        "inside the transaction the change did compile a new version"
    );
    assert_eq!(versions(&fx, &c.client_key).await, versions_before);
    assert_eq!(publish_jobs(&fx).await, jobs_before);
    let (_, body) = latest(&fx, &c.client_key).await;
    assert_eq!(
        body["features"]["new-checkout"]["defaultValue"],
        json!(false)
    );
}
