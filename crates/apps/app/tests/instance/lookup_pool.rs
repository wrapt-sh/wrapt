//! The lookups that modules make inside their transactions answer from a pool of their own
//! (ADR-0003, PJ8i). Requests and jobs that hold every connection of the main pool, each waiting
//! for such an answer, would otherwise wait for each other until the acquire timeout.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::{MAYA, TOM, login};
use wrapt_app::ProcessRole;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::{Db, DbConfig, PluginPoolConfig, ProcessKind, Schema};
use wrapt_privacy_api::{IdentifierKind, PrivacyService};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn module_lookups_answer_while_the_main_pool_is_exhausted() {
    let t = support::app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let platform = &t.app.platform;
    let cx = Ctx::system("test", t.clock.clone());
    let pool = platform.db.pool();
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.unwrap());
    }
    let answers = async {
        let identity = &platform.identity;
        let maya = identity.user(MAYA).await.unwrap().unwrap();
        assert_eq!(
            identity.users_by_email(&[maya.email]).await.unwrap().len(),
            1
        );
        let names = identity.display_names(&cx, &[MAYA, TOM]).await.unwrap();
        assert_eq!(names.len(), 2);
        // The modules' membership providers are asked too.
        let principal = identity.principal_for(TOM, PrincipalKind::Session).await;
        assert!(principal.unwrap().is_some());
        let privacy = &platform.privacy;
        let gone = privacy
            .is_tombstoned(&cx, IdentifierKind::Email, "nobody@acme.example")
            .await;
        assert!(!gone.unwrap());
        assert!(
            privacy
                .held(&cx, &[MAYA.as_uuid()])
                .await
                .unwrap()
                .is_empty()
        );
    };
    tokio::time::timeout(Duration::from_secs(5), answers)
        .await
        .expect("the lookups do not wait for the main pool");
}

/// ADR-0115: a plugin with a login of its own reads its tables only through it, in lookups too.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_membership_lookup_uses_the_plugins_own_login() {
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let admin = test.connect_options();
    login::with_login("notes", &admin, || async {
        let mut cfg = DbConfig::new(login::url(&test, "notes"));
        cfg.plugin_pools.insert(
            "notes".to_owned(),
            PluginPoolConfig {
                url: login::url(&test, "notes"),
                max_connections: 2,
            },
        );
        let db = Db::connect_with(test.connect_options(), &cfg, ProcessKind::Server)
            .await
            .unwrap();
        let config = support::config(&test, &[]);
        let t = support::build_on_with_db(test, config, ProcessRole::Server, vec![], db).await;
        support::load_fixture_people(&t).await;
        let platform = &t.app.platform;
        let notes = platform.db.for_schema(&Schema::new("notes"));
        let mut held = Vec::new();
        for _ in 0..2 {
            held.push(notes.acquire().await.unwrap());
        }
        let ask = || platform.identity.principal_for(TOM, PrincipalKind::Session);
        tokio::time::timeout(Duration::from_millis(500), ask())
            .await
            .expect_err("the lookup went around the login of Notes");
        drop(held);
        assert!(ask().await.unwrap().is_some());
    })
    .await;
}
