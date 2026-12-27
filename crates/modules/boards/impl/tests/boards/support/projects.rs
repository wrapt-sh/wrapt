//! The registry in memory for the project rules Boards leans on (PJ5): `find` by slug or id for
//! the resolver, and the projects view identity builds an owner's principal from (isolation,
//! member projects, modules off). Rows are also written to `projects.project`, because
//! `boards.board.project_id` has a real foreign key.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleOff, Principal, ProjectSet};
use wrapt_core::time::Timestamp;
use wrapt_identity::{IdentityError, ProjectMemberRole, ProjectsProvider, ProjectsView};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError,
    ResolvedProject,
};

pub const ALPHA: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_a001);
pub const BETA: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_b002);

pub struct FakeProjects {
    pub rows: Mutex<Vec<Project>>,
    /// The projects view per user; absent is isolation off.
    pub views: Mutex<HashMap<UserId, ProjectsView>>,
}

impl FakeProjects {
    pub fn new() -> std::sync::Arc<Self> {
        let me = std::sync::Arc::new(Self {
            rows: Mutex::new(Vec::new()),
            views: Mutex::new(HashMap::new()),
        });
        me.add(DEFAULT_PROJECT_ID, "default", "Default");
        me
    }

    pub fn add(&self, id: Uuid, slug: &str, name: &str) {
        let at: Timestamp = "2026-11-13T09:00:00Z".parse().unwrap();
        self.rows.lock().unwrap().push(Project {
            id: ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: name.to_owned(),
            description: format!("{name} project"),
            currency: "USD".to_owned(),
            status: ProjectStatus::Active,
            archived_at: None,
            version: wrapt_core::Version::INITIAL,
            created_at: at,
            updated_at: at,
        });
    }

    pub fn archive(&self, id: Uuid) {
        for p in self.rows.lock().unwrap().iter_mut() {
            if p.id.as_uuid() == id {
                p.status = ProjectStatus::Archived;
                p.archived_at = Some("2026-11-13T10:00:00Z".parse().unwrap());
            }
        }
    }

    /// Isolation on for `user`, a member of `projects`, with `off` modules switched off.
    pub fn isolate(&self, user: UserId, projects: &[Uuid], off: &[(&str, Uuid)]) {
        self.views.lock().unwrap().insert(
            user,
            ProjectsView {
                isolation_on: true,
                member_projects: projects.to_vec(),
                off: off
                    .iter()
                    .map(|(module, project)| ModuleOff {
                        module: (*module).to_owned(),
                        project: *project,
                    })
                    .collect(),
            },
        );
    }

    /// A session scoped to `projects` (isolation on), with `off` modules switched off there.
    pub fn scoped(p: Principal, projects: &[Uuid], off: &[(&str, Uuid)]) -> Principal {
        p.with_projects(ProjectSet::list(projects.iter().copied()))
            .with_modules_off(off.iter().map(|(module, project)| ModuleOff {
                module: (*module).to_owned(),
                project: *project,
            }))
    }
}

#[async_trait]
impl ProjectDirectory for FakeProjects {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        let id = key.parse::<Uuid>().ok();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|p| Some(p.id.as_uuid()) == id || p.slug == key)
            .cloned()
            .map(|project| ResolvedProject {
                project,
                renamed_from: None,
            }))
    }
}

impl ProjectsProvider for FakeProjects {
    fn projects_for_many<'a>(
        &'a self,
        users: &'a [UserId],
    ) -> BoxFuture<'a, Result<HashMap<UserId, ProjectsView>, IdentityError>> {
        Box::pin(async move {
            let views = self.views.lock().unwrap();
            Ok(users
                .iter()
                .map(|u| (*u, views.get(u).cloned().unwrap_or_default()))
                .collect())
        })
    }

    fn resolve_slug<'a>(
        &'a self,
        slug: &'a str,
    ) -> BoxFuture<'a, Result<Option<Uuid>, IdentityError>> {
        Box::pin(async move {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .find(|p| p.slug == slug)
                .map(|p| p.id.as_uuid()))
        })
    }

    fn on_user_created<'a>(
        &'a self,
        _tx: &'a mut wrapt_db::Tx,
        _user: UserId,
        _requested: &'a [(Uuid, ProjectMemberRole)],
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async { Ok(()) })
    }
}
