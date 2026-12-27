//! A fictional projects directory for the Tasks tests: the Default project (the first, seeded by
//! the projects migration) plus any the test adds. The registry itself lives in another module;
//! the composed-app tests (`api_tasks`) use the real one.
#![allow(dead_code, clippy::unwrap_used)]

use async_trait::async_trait;
use std::sync::Mutex;
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};
use wrapt_projects_api::{
    DEFAULT_PROJECT_ID, Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError,
    ResolvedProject,
};

pub struct TestDirectory(Mutex<Vec<Project>>);

impl Default for TestDirectory {
    fn default() -> Self {
        let directory = Self(Mutex::new(Vec::new()));
        directory.push(DEFAULT_PROJECT_ID, "default", "Default");
        directory
    }
}

impl TestDirectory {
    fn push(&self, id: Uuid, slug: &str, name: &str) {
        let at: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
        self.0.lock().unwrap().push(Project {
            id: ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: ProjectStatus::Active,
            archived_at: None,
            version: Version::try_from(1).unwrap(),
            created_at: at,
            updated_at: at,
        });
    }

    /// Adds a live project and returns its id.
    pub fn add(&self, slug: &str, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        self.push(id, slug, name);
        id
    }

    pub fn archive(&self, id: Uuid) {
        for p in self.0.lock().unwrap().iter_mut() {
            if p.id.as_uuid() == id {
                p.status = ProjectStatus::Archived;
            }
        }
    }
}

#[async_trait]
impl ProjectDirectory for TestDirectory {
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
