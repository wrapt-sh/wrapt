//! The `project` parameter convention (ADR-0112 "Creating and listing"): every branch of
//! `resolve_project`, with isolation off (`Unscoped`) and on (`List`, `All`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::{ErrorCode, HasErrorCode, Timestamp, Version};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectChoice, ProjectDirectory, ProjectId, ProjectStatus,
    ProjectsError, ResolvedProject, resolve_project, resolve_project_or_all,
};

const HALCYON: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0a01);
const ORCHID: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0a02);

fn project(id: Uuid, slug: &str, status: ProjectStatus) -> Project {
    let t = Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
    Project {
        id: ProjectId::from_uuid(id),
        slug: slug.to_owned(),
        name: slug.to_owned(),
        description: String::new(),
        currency: "USD".to_owned(),
        status,
        archived_at: None,
        version: Version::INITIAL,
        created_at: t,
        updated_at: t,
    }
}

struct Dir(Vec<Project>);

#[async_trait]
impl ProjectDirectory for Dir {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        Ok(self
            .0
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

fn dir() -> Dir {
    Dir(vec![
        project(DEFAULT_PROJECT_ID, "default", ProjectStatus::Active),
        project(HALCYON, "halcyon", ProjectStatus::Active),
        project(ORCHID, "orchid", ProjectStatus::Archived),
    ])
}

fn who(projects: ProjectSet) -> Principal {
    Principal::new(
        UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0001)),
        Role::Member,
        PrincipalKind::Session,
    )
    .with_projects(projects)
}

fn code(e: &ProjectsError) -> ErrorCode {
    e.error_code()
}

#[tokio::test]
async fn isolation_off_defaults_to_the_default_project() {
    let p = who(ProjectSet::Unscoped);
    let r = resolve_project(&dir(), &p, None, "tasks", true)
        .await
        .unwrap();
    assert_eq!(r.project.id.as_uuid(), DEFAULT_PROJECT_ID);
    // By slug and by id too.
    let r = resolve_project(&dir(), &p, Some("default"), "tasks", false)
        .await
        .unwrap();
    assert_eq!(r.project.slug, "default");
    let id = DEFAULT_PROJECT_ID.to_string();
    resolve_project(&dir(), &p, Some(&id), "tasks", false)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_blank_parameter_counts_as_missing() {
    let p = who(ProjectSet::Unscoped);
    let r = resolve_project(&dir(), &p, Some("  "), "tasks", false)
        .await
        .unwrap();
    assert_eq!(r.project.id.as_uuid(), DEFAULT_PROJECT_ID);
}

#[tokio::test]
async fn one_project_is_the_implicit_one() {
    let p = who(ProjectSet::list([HALCYON]));
    let r = resolve_project(&dir(), &p, None, "crm", true)
        .await
        .unwrap();
    assert_eq!(r.project.slug, "halcyon");
}

#[tokio::test]
async fn several_projects_need_the_parameter() {
    let p = who(ProjectSet::list([HALCYON, DEFAULT_PROJECT_ID]));
    let e = resolve_project(&dir(), &p, None, "crm", false)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::Required);
    assert_eq!(code(&e), ErrorCode::ProjectRequired);
    let r = resolve_project(&dir(), &p, Some("halcyon"), "crm", false)
        .await
        .unwrap();
    assert_eq!(r.project.slug, "halcyon");
}

#[tokio::test]
async fn no_project_at_all_and_all_set_need_the_parameter() {
    for set in [ProjectSet::list([]), ProjectSet::All] {
        let e = resolve_project(&dir(), &who(set), None, "crm", false)
            .await
            .unwrap_err();
        assert_eq!(code(&e), ErrorCode::ProjectRequired);
    }
}

#[tokio::test]
async fn unknown_and_invisible_projects_are_the_same_404() {
    let p = who(ProjectSet::list([HALCYON]));
    let unknown = resolve_project(&dir(), &p, Some("nope"), "crm", false)
        .await
        .unwrap_err();
    let invisible = resolve_project(&dir(), &p, Some("default"), "crm", false)
        .await
        .unwrap_err();
    assert_eq!(unknown, ProjectsError::NotFound);
    assert_eq!(invisible, ProjectsError::NotFound);
    assert_eq!(code(&unknown), ErrorCode::NotFound);
}

#[tokio::test]
async fn a_disabled_module_is_a_404_with_its_own_code() {
    let p = who(ProjectSet::list([HALCYON])).with_modules_off([ModuleOff {
        module: "crm".to_owned(),
        project: HALCYON,
    }]);
    let e = resolve_project(&dir(), &p, None, "crm", false)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::ModuleDisabled);
    assert_eq!(code(&e), ErrorCode::ProjectModuleDisabled);
    // Another module of the same project, and the same module elsewhere, are fine.
    resolve_project(&dir(), &p, None, "tasks", false)
        .await
        .unwrap();
    let p = p.with_projects(ProjectSet::list([HALCYON, DEFAULT_PROJECT_ID]));
    resolve_project(&dir(), &p, Some("default"), "crm", false)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_archived_project_is_read_only() {
    let p = who(ProjectSet::list([ORCHID]));
    let r = resolve_project(&dir(), &p, None, "tasks", false)
        .await
        .unwrap();
    assert_eq!(r.project.status, ProjectStatus::Archived);
    let e = resolve_project(&dir(), &p, None, "tasks", true)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::Archived);
    assert_eq!(code(&e), ErrorCode::ProjectArchived);
}

#[tokio::test]
async fn all_is_for_lists_only() {
    let p = who(ProjectSet::list([HALCYON, DEFAULT_PROJECT_ID]));
    let choice = resolve_project_or_all(&dir(), &p, Some("all"), "tasks", false)
        .await
        .unwrap();
    assert!(matches!(choice, ProjectChoice::All));
    let one = resolve_project_or_all(&dir(), &p, Some("halcyon"), "tasks", false)
        .await
        .unwrap();
    assert!(matches!(one, ProjectChoice::One(r) if r.project.slug == "halcyon"));
    // A single-project call refuses `all`.
    let e = resolve_project(&dir(), &p, Some("all"), "tasks", false)
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed);
    // `all` never applies to a write.
    let e = resolve_project_or_all(&dir(), &p, Some("all"), "tasks", true)
        .await
        .unwrap_err();
    assert_eq!(code(&e), ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn all_with_isolation_off_is_every_project() {
    let p = who(ProjectSet::Unscoped);
    let choice = resolve_project_or_all(&dir(), &p, Some("all"), "tasks", false)
        .await
        .unwrap();
    assert!(matches!(choice, ProjectChoice::All));
}

#[tokio::test]
async fn the_system_principal_and_admins_name_a_project() {
    let p = Principal::system();
    let r = resolve_project(&dir(), &p, Some("halcyon"), "tasks", true)
        .await
        .unwrap();
    assert_eq!(r.project.slug, "halcyon");
    let e = resolve_project(&dir(), &p, None, "tasks", true)
        .await
        .unwrap_err();
    assert_eq!(e, ProjectsError::Required);
}
