//! A projects directory for the tests: the Default project and the ones a test adds.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Mutex;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError,
    ResolvedProject,
};
use wrapt_testkit::TestDb;

pub const HALCYON: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0c01);
pub const MERIDIAN: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0c02);

#[derive(Default)]
pub struct Directory {
    projects: Mutex<Vec<Project>>,
}

fn project(id: Uuid, slug: &str) -> Project {
    let t = wrapt_core::Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
    Project {
        id: ProjectId::from_uuid(id),
        slug: slug.to_owned(),
        name: slug.to_owned(),
        description: String::new(),
        currency: "USD".to_owned(),
        status: ProjectStatus::Active,
        archived_at: None,
        version: Version::INITIAL,
        created_at: t,
        updated_at: t,
    }
}

impl Directory {
    /// Archives a registered project in the directory.
    pub fn archive(&self, id: Uuid) {
        for p in self.projects.lock().unwrap().iter_mut() {
            if p.id.as_uuid() == id {
                p.status = ProjectStatus::Archived;
            }
        }
    }

    /// Registers a project in the database (foreign keys) and in the directory.
    pub async fn add(&self, test: &TestDb, id: Uuid, slug: &str) {
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(slug)
            .execute(test.admin())
            .await
            .unwrap();
        self.projects.lock().unwrap().push(project(id, slug));
    }
}

#[async_trait]
impl ProjectDirectory for Directory {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        let found = if key == DEFAULT_PROJECT_ID.to_string() || key == "default" {
            Some(project(DEFAULT_PROJECT_ID, "default"))
        } else {
            self.projects
                .lock()
                .unwrap()
                .iter()
                .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
                .cloned()
        };
        Ok(found.map(|project| ResolvedProject {
            project,
            renamed_from: None,
        }))
    }
}
