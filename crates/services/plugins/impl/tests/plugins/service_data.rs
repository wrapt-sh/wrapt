//! `plugin_data` (PL8 T8, D7, amendments A3 and A10): documents of a service plugin, namespaced by
//! plugin and project, classified by the approved manifest, reachable by the plugin's own token,
//! an admin, and (through the host) a member; and the C15 handler that finds, exports, erases and
//! expires the documents attached to a person, in every plugin state. Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use support::service::Sw;
use support::{MAYA, TOM};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_plugins::{PluginsPrivacy, privacy_entry};
use wrapt_plugins_api::{
    DataAccess, DataAddress, DataWrite, PluginData, PluginState, PluginsError, PluginsService,
};
use wrapt_privacy_api::{
    Cutoffs, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};
use wrapt_projects_api::{
    Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError, ResolvedProject,
};

const P1: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0001);
const P2: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0002);
const P3: Uuid = Uuid::from_u128(0x0192_dddd_0000_7000_8000_0000_0000_0003);
const DATA: &str = "acme-data";
const OTHER: &str = "acme-other";
const PERSON: Uuid = Uuid::from_u128(0x0192_ffff_0000_7000_8000_0000_0000_0009);

struct Directory(Mutex<Vec<Project>>);

impl Directory {
    fn new() -> Arc<Self> {
        let at: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
        let project = |id: Uuid, slug: &str| Project {
            id: ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: slug.to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: ProjectStatus::Active,
            archived_at: None,
            version: Version::try_from(1).unwrap(),
            created_at: at,
            updated_at: at,
        };
        Arc::new(Self(Mutex::new(vec![
            project(P1, "alpha"),
            project(P2, "beta"),
            project(P3, "gamma"),
        ])))
    }
}

#[async_trait]
impl ProjectDirectory for Directory {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

fn perms(plugin_consumes: &[&str]) -> Value {
    json!({
        "scopes": ["notes:read"],
        "data_classes": ["internal", "crm.pii"],
        "events_publish": [],
        "events_consume": plugin_consumes,
        "data_collections": [
            {"name": "state", "data_class": "internal"},
            {"name": "people", "data_class": "crm.pii"},
        ],
    })
}

/// `acme-data` and `acme-other`, both with the collections `state` (internal) and `people`
/// (crm.pii), installed for projects 1 and 2.
async fn world() -> Sw {
    let mut s = Sw::start(perms(&[])).await;
    s.w.plugins.bind_project_directory(Directory::new());
    s.add_plugin(DATA, perms(&[]), vec![P1, P2]).await;
    s.add_plugin(OTHER, perms(&[]), vec![P1, P2]).await;
    s
}

fn plugin_cx(s: &Sw, id: &str, classes: &[DataClass], projects: &[Uuid]) -> Ctx {
    let p = Principal::new(MAYA, Role::Member, PrincipalKind::ServiceAccount)
        .with_plugin(id)
        .with_data_classes(classes.iter().copied().collect::<DataClassSet>())
        .with_projects(ProjectSet::list(projects.iter().copied()));
    wrapt_testkit::ctx_for(p, s.w.clock.clone())
}

fn admin_cx(s: &Sw, classes: &[DataClass]) -> Ctx {
    let p = Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
        .with_data_classes(classes.iter().copied().collect::<DataClassSet>())
        .with_projects(ProjectSet::All);
    wrapt_testkit::ctx_for(p, s.w.clock.clone())
}

fn member_cx(s: &Sw, classes: &[DataClass], projects: &[Uuid]) -> Ctx {
    let p = Principal::new(TOM, Role::Member, PrincipalKind::Session)
        .with_data_classes(classes.iter().copied().collect::<DataClassSet>())
        .with_projects(ProjectSet::list(projects.iter().copied()));
    wrapt_testkit::ctx_for(p, s.w.clock.clone())
}

fn at<'a>(
    access: DataAccess,
    plugin: &'a str,
    project: &'a str,
    collection: &'a str,
) -> DataAddress<'a> {
    DataAddress {
        access,
        plugin,
        project: Some(project),
        collection,
    }
}

fn svc(plugin: &str, project: &str, collection: &str) -> DataAddress<'static> {
    // Leaking three short strings per call keeps the helper signature simple in tests.
    let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
    DataAddress {
        access: DataAccess::Service,
        plugin: leak(plugin),
        project: Some(leak(project)),
        collection: leak(collection),
    }
}

fn w(doc: Value) -> DataWrite {
    DataWrite {
        doc,
        subject_user_id: None,
    }
}

fn is_invalid(e: &PluginsError, code: &str) -> bool {
    matches!(e, PluginsError::Invalid(f) if f.iter().any(|x| x.code == code))
}

#[tokio::test]
async fn a_document_round_trips_and_if_match_guards_the_version() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1, P2]);
    let a = svc(DATA, "alpha", "state");
    let created =
        s.w.plugins
            .data_put(&cx, a, "k1", w(json!({"n": 1})), None)
            .await
            .unwrap();
    assert!(created.created);
    assert_eq!(created.doc.version, 1);
    assert_eq!(created.doc.project_id, P1);
    let got = s.w.plugins.data_get(&cx, a, "k1").await.unwrap();
    assert_eq!(got.doc, json!({"n": 1}));

    // Replace at the version read.
    let v2 =
        s.w.plugins
            .data_put(&cx, a, "k1", w(json!({"n": 2})), Some(1))
            .await
            .unwrap();
    assert!(!v2.created);
    assert_eq!(v2.doc.version, 2);
    // A stale version conflicts and says what is stored.
    let err =
        s.w.plugins
            .data_put(&cx, a, "k1", w(json!({"n": 3})), Some(1))
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::VersionConflict { current: 2 });
    assert_eq!(
        s.w.plugins.data_get(&cx, a, "k1").await.unwrap().doc,
        json!({"n": 2})
    );
    // If-Match on a missing document is not found, never a create.
    let err =
        s.w.plugins
            .data_put(&cx, a, "nope", w(json!(1)), Some(1))
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::NotFound);
    // Delete at a stale version conflicts; at the current one it deletes; then it is gone.
    let err =
        s.w.plugins
            .data_delete(&cx, a, "k1", Some(1))
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::VersionConflict { current: 2 });
    s.w.plugins
        .data_delete(&cx, a, "k1", Some(2))
        .await
        .unwrap();
    assert_eq!(
        s.w.plugins.data_get(&cx, a, "k1").await.unwrap_err(),
        PluginsError::NotFound
    );
    assert_eq!(
        s.w.plugins
            .data_delete(&cx, a, "k1", None)
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
}

#[tokio::test]
async fn a_list_pages_in_key_order() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1]);
    let a = svc(DATA, "alpha", "state");
    for k in ["c", "a", "b"] {
        s.w.plugins
            .data_put(&cx, a, k, w(json!(k)), None)
            .await
            .unwrap();
    }
    let page = s.w.plugins.data_list(&cx, a, None, 2).await.unwrap();
    let keys: Vec<_> = page.items.iter().map(|d| d.key.as_str()).collect();
    assert_eq!(keys, ["a", "b"]);
    let cursor = page.next_cursor.expect("one more");
    let rest =
        s.w.plugins
            .data_list(&cx, a, Some(&cursor), 2)
            .await
            .unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.items[0].key, "c");
    assert!(rest.next_cursor.is_none());
}

#[tokio::test]
async fn plugin_a_cannot_read_list_or_write_plugin_bs_rows() {
    let s = world().await;
    let a_cx = plugin_cx(&s, DATA, &[], &[P1]);
    let b_cx = plugin_cx(&s, OTHER, &[], &[P1]);
    s.w.plugins
        .data_put(
            &a_cx,
            svc(DATA, "alpha", "state"),
            "same",
            w(json!("a's")),
            None,
        )
        .await
        .unwrap();
    // B has the same collection and key: it sees nothing of A's.
    let b = svc(OTHER, "alpha", "state");
    assert_eq!(
        s.w.plugins.data_get(&b_cx, b, "same").await.unwrap_err(),
        PluginsError::NotFound
    );
    assert!(
        s.w.plugins
            .data_list(&b_cx, b, None, 10)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    s.w.plugins
        .data_put(&b_cx, b, "same", w(json!("b's")), None)
        .await
        .unwrap();
    assert_eq!(
        s.w.plugins
            .data_get(&a_cx, svc(DATA, "alpha", "state"), "same")
            .await
            .unwrap()
            .doc,
        json!("a's")
    );
    // B's token naming A's path is refused, for every method.
    let a_path = svc(DATA, "alpha", "state");
    assert_eq!(
        s.w.plugins
            .data_get(&b_cx, a_path, "same")
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    assert_eq!(
        s.w.plugins
            .data_put(&b_cx, a_path, "same", w(json!(0)), None)
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    assert_eq!(
        s.w.plugins
            .data_delete(&b_cx, a_path, "same", None)
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    assert_eq!(
        s.w.plugins
            .data_list(&b_cx, a_path, None, 10)
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
}

#[tokio::test]
async fn projects_are_isolated_and_the_token_must_hold_the_project() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1, P2, P3]);
    s.w.plugins
        .data_put(&cx, svc(DATA, "alpha", "state"), "k", w(json!("one")), None)
        .await
        .unwrap();
    s.w.plugins
        .data_put(&cx, svc(DATA, "beta", "state"), "k", w(json!("two")), None)
        .await
        .unwrap();
    assert_eq!(
        s.w.plugins
            .data_get(&cx, svc(DATA, "alpha", "state"), "k")
            .await
            .unwrap()
            .doc,
        json!("one")
    );
    assert_eq!(
        s.w.plugins
            .data_get(&cx, svc(DATA, "beta", "state"), "k")
            .await
            .unwrap()
            .doc,
        json!("two")
    );
    // The principal reaches gamma but the plugin's token was approved for alpha and beta only.
    let gamma = svc(DATA, "gamma", "state");
    assert_eq!(
        s.w.plugins.data_get(&cx, gamma, "k").await.unwrap_err(),
        PluginsError::NotFound
    );
    assert_eq!(
        s.w.plugins
            .data_put(&cx, gamma, "k", w(json!(1)), None)
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
    // A principal that does not reach beta cannot name it.
    let narrow = plugin_cx(&s, DATA, &[], &[P1]);
    assert_eq!(
        s.w.plugins
            .data_get(&narrow, svc(DATA, "beta", "state"), "k")
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
    // Without a project it needs exactly one to default to: two is `project.required`.
    let both = DataAddress {
        project: None,
        ..svc(DATA, "x", "state")
    };
    let err = s.w.plugins.data_get(&cx, both, "k").await.unwrap_err();
    assert!(is_invalid(&err, "project.required"), "{err:?}");
    // With exactly one reachable project it is the default.
    let one = plugin_cx(&s, DATA, &[], &[P2]);
    let dflt = DataAddress {
        project: None,
        ..svc(DATA, "x", "state")
    };
    assert_eq!(
        s.w.plugins.data_get(&one, dflt, "k").await.unwrap().doc,
        json!("two")
    );
}

#[tokio::test]
async fn a_plugin_token_in_a_project_where_the_plugin_is_off_is_refused() {
    use wrapt_core::principal::ModuleOff;
    let s = world().await;
    let off = |plugin: &str, project: Uuid| ModuleOff {
        module: plugin.to_owned(),
        project,
    };
    // The plugin is off in alpha (P1) and on in beta (P2); `acme-other` is off in beta only.
    let p = Principal::new(MAYA, Role::Member, PrincipalKind::ServiceAccount)
        .with_plugin(DATA)
        .with_projects(ProjectSet::list([P1, P2]))
        .with_modules_off([off(DATA, P1), off(OTHER, P2)]);
    let cx = wrapt_testkit::ctx_for(p, s.w.clock.clone());
    let alpha = svc(DATA, "alpha", "state");
    assert_eq!(
        s.w.plugins
            .data_put(&cx, alpha, "k", w(json!(1)), None)
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
    assert_eq!(
        s.w.plugins.data_get(&cx, alpha, "k").await.unwrap_err(),
        PluginsError::NotFound
    );
    // The same call where the plugin is on succeeds (another plugin's off pair does not matter).
    let beta = svc(DATA, "beta", "state");
    s.w.plugins
        .data_put(&cx, beta, "k", w(json!(2)), None)
        .await
        .unwrap();
    assert_eq!(
        s.w.plugins.data_get(&cx, beta, "k").await.unwrap().doc,
        json!(2)
    );
}

#[tokio::test]
async fn a_collection_needs_its_class_for_the_token_and_for_an_admin() {
    let s = world().await;
    let people = svc(DATA, "alpha", "people");
    // The token without the class is refused; with it, it works.
    let no_class = plugin_cx(&s, DATA, &[], &[P1]);
    assert_eq!(
        s.w.plugins
            .data_put(&no_class, people, "p", w(json!({})), None)
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    let with = plugin_cx(&s, DATA, &[DataClass::CrmPii], &[P1]);
    s.w.plugins
        .data_put(
            &with,
            people,
            "p",
            w(json!({"email": "ada@example.test"})),
            None,
        )
        .await
        .unwrap();
    // An admin without the class is refused too; with it, the admin reads.
    assert_eq!(
        s.w.plugins
            .data_get(&admin_cx(&s, &[]), people, "p")
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    assert_eq!(
        s.w.plugins
            .data_list(&admin_cx(&s, &[]), people, None, 5)
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    let doc =
        s.w.plugins
            .data_get(&admin_cx(&s, &[DataClass::CrmPii]), people, "p")
            .await
            .unwrap();
    assert_eq!(doc.doc["email"], "ada@example.test");
    // The internal collection needs no class from either.
    s.w.plugins
        .data_put(
            &no_class,
            svc(DATA, "alpha", "state"),
            "s",
            w(json!(1)),
            None,
        )
        .await
        .unwrap();
    s.w.plugins
        .data_get(&admin_cx(&s, &[]), svc(DATA, "alpha", "state"), "s")
        .await
        .unwrap();
}

#[tokio::test]
async fn undeclared_collections_bad_names_and_limits_are_refused() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1]);
    let err =
        s.w.plugins
            .data_get(&cx, svc(DATA, "alpha", "ghost"), "k")
            .await
            .unwrap_err();
    assert!(is_invalid(&err, "not_declared"), "{err:?}");
    let err =
        s.w.plugins
            .data_get(&cx, svc(DATA, "alpha", "Bad Name"), "k")
            .await
            .unwrap_err();
    assert!(is_invalid(&err, "collection_invalid"), "{err:?}");
    let a = svc(DATA, "alpha", "state");
    let err = s.w.plugins.data_get(&cx, a, "UPPER").await.unwrap_err();
    assert!(is_invalid(&err, "key_invalid"), "{err:?}");
    let long = "k".repeat(65);
    let err =
        s.w.plugins
            .data_put(&cx, a, &long, w(json!(1)), None)
            .await
            .unwrap_err();
    assert!(is_invalid(&err, "key_invalid"), "{err:?}");

    // 256 KiB is the cap.
    let big = json!({"x": "a".repeat(256 * 1024)});
    let err =
        s.w.plugins
            .data_put(&cx, a, "big", w(big), None)
            .await
            .unwrap_err();
    assert!(
        matches!(
            err,
            PluginsError::Refused {
                code: "data_too_large",
                ..
            }
        ),
        "{err:?}"
    );
    let ok = json!({"x": "a".repeat(200 * 1024)});
    s.w.plugins
        .data_put(&cx, a, "fits", w(ok), None)
        .await
        .unwrap();

    // 10 000 documents per plugin and project: the next create is refused, a replace is not.
    sqlx::query(
        "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc) \
         SELECT $1, $2, 'state', 'bulk-' || g, '{}'::jsonb FROM generate_series(1, 9998) g",
    )
    .bind(DATA)
    .bind(P1)
    .execute(s.w.test.admin())
    .await
    .unwrap();
    // 9998 + "fits" = 9999: one more fits, then the project is full.
    s.w.plugins
        .data_put(&cx, a, "last", w(json!(1)), None)
        .await
        .unwrap();
    let err =
        s.w.plugins
            .data_put(&cx, a, "one-too-many", w(json!(1)), None)
            .await
            .unwrap_err();
    assert!(
        matches!(
            err,
            PluginsError::Refused {
                code: "data_limit_reached",
                ..
            }
        ),
        "{err:?}"
    );
    s.w.plugins
        .data_put(&cx, a, "last", w(json!(2)), None)
        .await
        .unwrap();
    // The limit is per project: beta is empty.
    let both = plugin_cx(&s, DATA, &[], &[P1, P2]);
    s.w.plugins
        .data_put(&both, svc(DATA, "beta", "state"), "k", w(json!(1)), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn agents_and_other_callers_are_refused_at_the_service_door() {
    let s = world().await;
    let a = svc(DATA, "alpha", "state");
    for cx in [s.w.agent(), s.w.member(), s.w.guest()] {
        assert_eq!(
            s.w.plugins.data_get(&cx, a, "k").await.unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins
                .data_put(&cx, a, "k", w(json!(1)), None)
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins
                .data_delete(&cx, a, "k", None)
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins.data_list(&cx, a, None, 5).await.unwrap_err(),
            PluginsError::Forbidden
        );
    }
    // An admin is allowed.
    s.w.plugins
        .data_put(&admin_cx(&s, &[]), a, "k", w(json!(1)), None)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_reads_and_writes_through_the_host_within_their_projects_and_classes() {
    let s = world().await;
    let plugin = plugin_cx(&s, DATA, &[DataClass::CrmPii], &[P1, P2]);
    s.w.plugins
        .data_put(
            &plugin,
            svc(DATA, "alpha", "state"),
            "k",
            w(json!("seen")),
            None,
        )
        .await
        .unwrap();
    s.w.plugins
        .data_put(
            &plugin,
            svc(DATA, "beta", "state"),
            "k",
            w(json!("hidden")),
            None,
        )
        .await
        .unwrap();
    s.w.plugins
        .data_put(
            &plugin,
            svc(DATA, "alpha", "people"),
            "p",
            w(json!("pii")),
            None,
        )
        .await
        .unwrap();

    let member = member_cx(&s, &[], &[P1]);
    let v = |c| at(DataAccess::Viewer, DATA, "alpha", c);
    assert_eq!(
        s.w.plugins
            .data_get(&member, v("state"), "k")
            .await
            .unwrap()
            .doc,
        json!("seen")
    );
    // The member writes through the host; the version moves.
    let written =
        s.w.plugins
            .data_put(&member, v("state"), "k", w(json!("edited")), Some(1))
            .await
            .unwrap();
    assert_eq!(written.doc.version, 2);
    s.w.plugins
        .data_put(&member, v("state"), "k2", w(json!(1)), None)
        .await
        .unwrap();
    assert_eq!(
        s.w.plugins
            .data_list(&member, v("state"), None, 10)
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    s.w.plugins
        .data_delete(&member, v("state"), "k2", None)
        .await
        .unwrap();
    // The class is needed here too.
    assert_eq!(
        s.w.plugins
            .data_get(&member, v("people"), "p")
            .await
            .unwrap_err(),
        PluginsError::Forbidden
    );
    let classed = member_cx(&s, &[DataClass::CrmPii], &[P1]);
    assert_eq!(
        s.w.plugins
            .data_get(&classed, v("people"), "p")
            .await
            .unwrap()
            .doc,
        json!("pii")
    );
    // A project the member does not belong to is not found, never confirmed.
    let beta = at(DataAccess::Viewer, DATA, "beta", "state");
    assert_eq!(
        s.w.plugins.data_get(&member, beta, "k").await.unwrap_err(),
        PluginsError::NotFound
    );
    // Another plugin's documents are not reachable through this plugin's path.
    let other = at(DataAccess::Viewer, OTHER, "alpha", "state");
    assert_eq!(
        s.w.plugins.data_get(&member, other, "k").await.unwrap_err(),
        PluginsError::NotFound
    );
}

#[tokio::test]
async fn the_viewer_door_refuses_agents_guests_and_the_plugins_own_token() {
    let s = world().await;
    let v = at(DataAccess::Viewer, DATA, "alpha", "state");
    for cx in [s.w.agent(), s.w.guest(), plugin_cx(&s, DATA, &[], &[P1])] {
        assert_eq!(
            s.w.plugins.data_get(&cx, v, "k").await.unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins
                .data_put(&cx, v, "k", w(json!(1)), None)
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins
                .data_delete(&cx, v, "k", None)
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            s.w.plugins.data_list(&cx, v, None, 5).await.unwrap_err(),
            PluginsError::Forbidden
        );
    }
}

#[tokio::test]
async fn a_viewer_cannot_attach_or_detach_a_person() {
    let s = world().await;
    let plugin = plugin_cx(&s, DATA, &[], &[P1]);
    let a = svc(DATA, "alpha", "state");
    let about = DataWrite {
        doc: json!("note"),
        subject_user_id: Some(PERSON),
    };
    s.w.plugins
        .data_put(&plugin, a, "k", about, None)
        .await
        .unwrap();
    let member = member_cx(&s, &[], &[P1]);
    let v = at(DataAccess::Viewer, DATA, "alpha", "state");
    // The viewer may not name a subject ...
    let attach = DataWrite {
        doc: json!("x"),
        subject_user_id: Some(TOM.as_uuid()),
    };
    let err =
        s.w.plugins
            .data_put(&member, v, "k", attach, None)
            .await
            .unwrap_err();
    assert!(is_invalid(&err, "not_allowed"), "{err:?}");
    // ... and an edit keeps the subject the plugin set, so erasure still finds it.
    s.w.plugins
        .data_put(&member, v, "k", w(json!("edited")), None)
        .await
        .unwrap();
    let doc = s.w.plugins.data_get(&plugin, a, "k").await.unwrap();
    assert_eq!(doc.subject_user_id, Some(PERSON));
    assert_eq!(doc.doc, json!("edited"));
}

#[tokio::test]
async fn a_plugin_that_is_not_enabled_has_no_data_door() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1]);
    let a = svc(DATA, "alpha", "state");
    s.w.plugins
        .data_put(&cx, a, "k", w(json!(1)), None)
        .await
        .unwrap();
    s.w.plugins.disable(&s.w.admin(), DATA).await.unwrap();
    let err =
        s.w.plugins
            .data_get(&admin_cx(&s, &[]), a, "k")
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::InvalidState("not_enabled"));
    // A runner or native plugin is no service plugin; an unknown id is not found.
    let err =
        s.w.plugins
            .data_get(&admin_cx(&s, &[]), svc("meetings", "alpha", "state"), "k")
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::InvalidState("not_a_service_plugin"));
    let err =
        s.w.plugins
            .data_get(&admin_cx(&s, &[]), svc("ghost", "alpha", "state"), "k")
            .await
            .unwrap_err();
    assert_eq!(err, PluginsError::NotFound);
}

#[tokio::test]
async fn purge_deletes_the_documents() {
    let s = world().await;
    let cx = plugin_cx(&s, DATA, &[], &[P1]);
    s.w.plugins
        .data_put(&cx, svc(DATA, "alpha", "state"), "k", w(json!(1)), None)
        .await
        .unwrap();
    s.w.plugins.remove(&s.w.admin(), DATA).await.unwrap();
    let count = |plugin: &'static str| {
        let s = &s;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM plugins.plugin_data WHERE plugin_id = $1",
            )
            .bind(plugin)
            .fetch_one(s.w.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(count(DATA).await, 1, "kept while removed");
    s.w.plugins.purge(&s.w.admin(), DATA, DATA).await.unwrap();
    assert_eq!(count(DATA).await, 0);
}

// The C15 handler --------------------------------------------------------------------------------

fn pcx(s: &Sw) -> PrivacyCtx {
    PrivacyCtx::system("plugins", s.w.clock.clone(), LegalHolds::default(), None)
}

fn subject(user: Uuid) -> SubjectIdentifiers {
    let mut ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ids.user_ids.push(user);
    ids
}

async fn seed_subject_docs(s: &Sw) {
    let cx = plugin_cx(s, DATA, &[DataClass::CrmPii], &[P1, P2]);
    for (project, collection, key, who) in [
        ("alpha", "state", "mine", Some(PERSON)),
        ("beta", "people", "mine-too", Some(PERSON)),
        ("alpha", "state", "theirs", Some(TOM.as_uuid())),
        ("alpha", "state", "nobody", None),
    ] {
        let write = DataWrite {
            doc: json!({"who": key}),
            subject_user_id: who,
        };
        s.w.plugins
            .data_put(&cx, svc(DATA, project, collection), key, write, None)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_privacy_handler_finds_exports_and_erases_a_persons_documents_while_disabled() {
    let s = world().await;
    seed_subject_docs(&s).await;
    // The plugin is switched off, then removed: the handler still serves the person.
    s.w.plugins.disable(&s.w.admin(), DATA).await.unwrap();
    s.w.plugins.remove(&s.w.admin(), DATA).await.unwrap();
    assert_eq!(s.w.state_of(DATA).await, PluginState::Maintenance.as_str());

    let h = PluginsPrivacy::new(s.w.db.clone());
    assert_eq!(h.module(), "plugins");
    let found = h.find(&pcx(&s), &subject(PERSON)).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        (
            found[0].store.as_str(),
            found[0].relation.as_str(),
            found[0].count
        ),
        ("plugins.plugin_data", DATA, 2)
    );

    let bundle = h.export(&pcx(&s), &subject(PERSON)).await.unwrap();
    assert_eq!(bundle.sections.len(), 1);
    let rows = &bundle.sections[0].rows;
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.data["plugin"] == DATA));
    // The classified collection carries its class in the row ACL.
    let people = rows
        .iter()
        .find(|r| r.data["collection"] == "people")
        .unwrap();
    assert_eq!(
        people.acl.as_ref().unwrap().data_classes,
        vec![DataClass::CrmPii]
    );
    let state = rows
        .iter()
        .find(|r| r.data["collection"] == "state")
        .unwrap();
    assert!(state.acl.as_ref().unwrap().data_classes.is_empty());

    // Only the system acts.
    let not_system = PrivacyCtx {
        ctx: s.w.admin(),
        ..pcx(&s)
    };
    assert!(h.find(&not_system, &subject(PERSON)).await.is_err());

    // Erasure deletes this person's documents and no one else's.
    let report = h
        .erase(&pcx(&s), &subject(PERSON), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(report.entries.iter().map(|e| e.count).sum::<u64>(), 2);
    assert!(h.find(&pcx(&s), &subject(PERSON)).await.unwrap().is_empty());
    assert_eq!(
        h.find(&pcx(&s), &subject(TOM.as_uuid())).await.unwrap()[0].count,
        1
    );
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM plugins.plugin_data WHERE plugin_id = $1")
            .bind(DATA)
            .fetch_one(s.w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        left, 2,
        "the other person's and the subject-less document stay"
    );
}

#[tokio::test]
async fn retention_expires_documents_attached_to_a_person_and_nothing_else() {
    let s = world().await;
    seed_subject_docs(&s).await;
    let h = PluginsPrivacy::new(s.w.db.clone());
    // Age every document by a day, then expire with a cutoff of "now".
    sqlx::query("UPDATE plugins.plugin_data SET updated_at = updated_at - interval '1 day'")
        .execute(s.w.test.admin())
        .await
        .unwrap();
    let cutoffs = Cutoffs {
        now: s.now(),
        before: [("plugins.plugin_data_subject".to_owned(), s.now())].into(),
        holds: LegalHolds::default(),
    };
    let report = h.expire(&pcx(&s), &cutoffs).await.unwrap();
    assert_eq!(
        report.entries[0].deleted, 3,
        "the three attached to a person"
    );
    let left: Vec<String> =
        sqlx::query_scalar("SELECT key FROM plugins.plugin_data WHERE plugin_id = $1")
            .bind(DATA)
            .fetch_all(s.w.test.admin())
            .await
            .unwrap();
    assert_eq!(left, ["nobody"]);
}

#[tokio::test]
async fn the_registry_entry_has_the_handler_and_the_sweeper_rule() {
    let s = world().await;
    let entry = privacy_entry(Arc::new(PluginsPrivacy::new(s.w.db.clone())));
    let registry = wrapt_privacy_api::PrivacyRegistry::builder()
        .entry(entry)
        .build()
        .unwrap();
    assert!(registry.handler("plugins").is_some());
    let rule = registry.rule("plugins.plugin_data_subject").unwrap();
    assert!(rule.enforcement.overridable(), "a sweeper rule");
    assert!(registry.stores().contains_key("plugins.plugin_data"));
    // PL8-3 D2: the ledger of forwarded calls is classified work data with its own sweeper rule.
    let rule = registry.rule("plugins.service_call_ledger_result").unwrap();
    assert!(rule.enforcement.overridable(), "a sweeper rule");
    let entry = privacy_entry(Arc::new(PluginsPrivacy::new(s.w.db.clone())));
    assert!(!entry.not_personal.contains(&"plugins.service_call_ledger"));
    assert!(
        entry
            .categories
            .iter()
            .any(|c| c.stores.contains(&"plugins.service_call_ledger"))
    );
}
