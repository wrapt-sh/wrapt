//! Contract tests of the projects API crate: error codes, event schemas and the guard registry.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use async_trait::async_trait;
use schemars::schema_for;
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_projects_api::{CurrencyGuard, CurrencyGuards, GuardReason, ProjectsError, events::*};

#[test]
fn errors_map_to_the_documented_codes() {
    let cases: Vec<(ProjectsError, ErrorCode, Option<&str>)> = vec![
        (
            ProjectsError::IsolationOff,
            ErrorCode::ProjectsIsolationOff,
            None,
        ),
        (ProjectsError::Archived, ErrorCode::ProjectArchived, None),
        (
            ProjectsError::ModuleNotSwitchable,
            ErrorCode::ProjectModuleNotSwitchable,
            None,
        ),
        (
            ProjectsError::CurrencyGuardsMissing(vec!["crm".into()]),
            ErrorCode::ProjectsCurrencyGuardsMissing,
            None,
        ),
        (
            ProjectsError::CurrencyHasAmounts {
                module: "crm".into(),
                reason: "x".into(),
            },
            ErrorCode::ProjectCurrencyHasAmounts,
            None,
        ),
        (
            ProjectsError::AgentUnsupported,
            ErrorCode::Forbidden,
            Some("projects.agent_unsupported"),
        ),
        (
            ProjectsError::LastAdmin,
            ErrorCode::Conflict,
            Some("projects.last_admin"),
        ),
        (
            ProjectsError::ResourceInUse,
            ErrorCode::Conflict,
            Some("project.resource_in_use"),
        ),
    ];
    for (err, code, module) in cases {
        assert_eq!(err.error_code(), code, "{err:?}");
        assert_eq!(err.module_code(), module, "{err:?}");
    }
}

#[test]
fn every_event_type_has_a_payload_schema_with_the_project_id() {
    for schema in [
        serde_json::to_value(schema_for!(ProjectCreatedV1)).unwrap(),
        serde_json::to_value(schema_for!(MemberAddedV1)).unwrap(),
        serde_json::to_value(schema_for!(ModuleDisabledV1)).unwrap(),
    ] {
        assert!(schema["properties"]["project_id"].is_object(), "{schema}");
    }
    assert_eq!(PROJECT_CREATED, "projects.project.created");
    assert_eq!(MODULE_DISABLED, "projects.module.disabled");
}

struct G(&'static str);

#[async_trait]
impl CurrencyGuard for G {
    fn module(&self) -> &str {
        self.0
    }
    async fn blocks_change(&self, _p: Uuid) -> Result<Option<GuardReason>, String> {
        Ok(None)
    }
}

#[test]
fn the_guard_registry_reports_the_missing_modules_and_replaces_a_guard() {
    let guards = CurrencyGuards::requiring(["crm", "campaigns"]);
    assert_eq!(
        guards.missing(),
        vec!["campaigns".to_owned(), "crm".to_owned()]
    );
    guards.register(Arc::new(G("crm")));
    guards.register(Arc::new(G("crm")));
    assert_eq!(guards.registered(), vec!["crm".to_owned()]);
    assert_eq!(guards.missing(), vec!["campaigns".to_owned()]);
    guards.register(Arc::new(G("campaigns")));
    assert!(guards.missing().is_empty());
}
