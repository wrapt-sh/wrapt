//! Start-up initialization (PJ1a plan decision 7): the members of Default and the first project's
//! currency. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use async_trait::async_trait;
use support::{IVY, MAYA, TOM, World, ZOE};
use wrapt_core::HasErrorCode;
use wrapt_projects::CurrencyInit;
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, FirstProjectCurrencySource, ProjectsError, ProjectsService,
};

struct Source {
    campaigns: Option<&'static str>,
    crm_holds_amounts: bool,
}

#[async_trait]
impl FirstProjectCurrencySource for Source {
    async fn campaigns_currency(&self) -> Result<Option<String>, String> {
        Ok(self.campaigns.map(str::to_owned))
    }
    async fn crm_holds_amounts(&self) -> Result<bool, String> {
        Ok(self.crm_holds_amounts)
    }
}

async fn flags(w: &World) -> (String, bool, bool) {
    sqlx::query_as("SELECT currency, currency_initialized, members_initialized FROM projects.project WHERE id = $1")
        .bind(DEFAULT_PROJECT_ID)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_migration_creates_default_with_no_members_until_the_start_up_pass() {
    let w = World::new().await;
    let (cur, cur_init, mem_init) = flags(&w).await;
    assert_eq!((cur.as_str(), cur_init, mem_init), ("USD", false, false));
    let members: i64 = sqlx::query_scalar("SELECT count(*) FROM projects.member")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(members, 0);
    let modules: i64 = sqlx::query_scalar("SELECT count(*) FROM projects.module_state")
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(modules, 0, "every module is on by default: no rows");
    assert!(!w.projects.isolation_on(), "projects.isolation is off");
}

#[tokio::test]
async fn every_user_becomes_a_member_of_default_and_workspace_admins_admins_once() {
    let w = World::new().await;
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    let n = w
        .projects
        .ensure_default_members(&w.system(), &users)
        .await
        .unwrap();
    assert_eq!(n, 4);
    assert_eq!(
        w.member_role(
            wrapt_projects_api::ProjectId::from_uuid(DEFAULT_PROJECT_ID),
            MAYA
        )
        .await
        .as_deref(),
        Some("admin")
    );
    for u in [TOM, ZOE, IVY] {
        assert_eq!(
            w.member_role(
                wrapt_projects_api::ProjectId::from_uuid(DEFAULT_PROJECT_ID),
                u
            )
            .await
            .as_deref(),
            Some("member")
        );
    }
    assert!(flags(&w).await.2);
    // Rerun is a no-op, also after an admin removed someone: the pass runs once.
    w.projects
        .remove_member(
            &w.admin(),
            wrapt_projects_api::ProjectId::from_uuid(DEFAULT_PROJECT_ID),
            ZOE,
        )
        .await
        .unwrap();
    assert_eq!(
        w.projects
            .ensure_default_members(&w.system(), &users)
            .await
            .unwrap(),
        0
    );
    assert!(
        w.member_role(
            wrapt_projects_api::ProjectId::from_uuid(DEFAULT_PROJECT_ID),
            ZOE
        )
        .await
        .is_none()
    );
}

#[tokio::test]
async fn members_are_not_written_once_isolation_is_on() {
    let w = World::new().await;
    w.force_isolation().await;
    let users = wrapt_projects::IdentityUsers::new(w.identity.clone(), w.clock.clone());
    assert_eq!(
        w.projects
            .ensure_default_members(&w.system(), &users)
            .await
            .unwrap(),
        0
    );
    assert!(!flags(&w).await.2);
}

#[tokio::test]
async fn a_matching_non_usd_currency_initializes_the_first_project() {
    let w = World::new().await;
    let src = Source {
        campaigns: Some("EUR"),
        crm_holds_amounts: false,
    };
    let out = w
        .projects
        .initialize_first_project_currency(&w.system(), &src)
        .await
        .unwrap();
    assert_eq!(
        out,
        CurrencyInit::Initialized {
            currency: "EUR".into()
        }
    );
    assert_eq!(flags(&w).await, ("EUR".to_owned(), true, false));
    assert!(
        w.event_types()
            .await
            .contains(&"projects.project.updated".to_owned())
    );
    // A rerun is a no-op, even with a different source.
    let other = Source {
        campaigns: Some("GBP"),
        // Even stored amounts change nothing once the project is initialized.
        crm_holds_amounts: true,
    };
    assert_eq!(
        w.projects
            .initialize_first_project_currency(&w.system(), &other)
            .await
            .unwrap(),
        CurrencyInit::AlreadyDone
    );
    assert_eq!(flags(&w).await.0, "EUR");
}

#[tokio::test]
async fn stored_crm_amounts_stop_an_uninitialized_start_up_and_change_nothing() {
    let w = World::new().await;
    let src = Source {
        campaigns: Some("EUR"),
        crm_holds_amounts: true,
    };
    let err = w
        .projects
        .initialize_first_project_currency(&w.system(), &src)
        .await
        .unwrap_err();
    assert_eq!(err, ProjectsError::CrmAmountsBeforeCurrency);
    assert_eq!(
        err.module_code(),
        Some("projects.crm_amounts_before_currency")
    );
    assert_eq!(err.error_code(), wrapt_core::ErrorCode::Conflict);
    assert_eq!(flags(&w).await, ("USD".to_owned(), false, false));
}

#[tokio::test]
async fn with_no_stored_currency_the_default_is_usd_and_the_flag_is_set() {
    let w = World::new().await;
    let src = Source {
        campaigns: None,
        crm_holds_amounts: false,
    };
    let out = w
        .projects
        .initialize_first_project_currency(&w.system(), &src)
        .await
        .unwrap();
    assert_eq!(
        out,
        CurrencyInit::Initialized {
            currency: "USD".into()
        }
    );
    assert_eq!(flags(&w).await, ("USD".to_owned(), true, false));
}
