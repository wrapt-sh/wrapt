//! A scripted projects registry for the project-resolution tests (ADR-0112, PJ4).

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Timestamp, Version};
use wrapt_projects_api::{
    Project, ProjectDirectory, ProjectId, ProjectStatus, ProjectsError, ResolvedProject,
    UserProjects,
};

/// Answers `memberships` from a table the test fills; `find` knows the projects a test registers. While isolation
/// is off (the default) every person reads as having no memberships, like the real registry.
#[derive(Default)]
pub struct FakeProjects {
    isolation_on: Mutex<bool>,
    members: Mutex<HashMap<Uuid, Vec<Uuid>>>,
    known: Mutex<Vec<Project>>,
    admins: Mutex<Vec<(Uuid, Uuid)>>,
    flips: Mutex<HashMap<Uuid, usize>>,
}

impl FakeProjects {
    /// Switches isolation on or off.
    pub fn isolation(&self, on: bool) {
        *self.isolation_on.lock().unwrap() = on;
    }

    /// Makes `find` know a project by its slug and id.
    pub fn register(&self, id: Uuid, slug: &str, archived: bool) {
        let now = Timestamp::from_jiff("2026-11-13T00:00:00Z".parse().unwrap());
        self.known.lock().unwrap().push(Project {
            id: ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: slug.to_uppercase(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: if archived {
                ProjectStatus::Archived
            } else {
                ProjectStatus::Active
            },
            archived_at: archived.then_some(now),
            version: Version::INITIAL,
            created_at: now,
            updated_at: now,
        });
    }

    /// Archives `project` after `lookups` more finds of it: the registry archives it between a
    /// module's lookup and its write.
    pub fn archive_after(&self, project: Uuid, lookups: usize) {
        self.flips.lock().unwrap().insert(project, lookups);
    }

    /// Makes `user` an admin of `project` (a member with the admin role).
    pub fn admin_of(&self, user: Uuid, project: Uuid) {
        self.admins.lock().unwrap().push((user, project));
    }

    /// Sets a person's memberships, earliest first.
    pub fn member_of(&self, user: Uuid, projects: &[Uuid]) {
        self.members.lock().unwrap().insert(user, projects.to_vec());
    }
}

#[async_trait]
impl ProjectDirectory for FakeProjects {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        {
            let mut known = self.known.lock().unwrap();
            let mut flips = self.flips.lock().unwrap();
            for p in known
                .iter_mut()
                .filter(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            {
                let id = p.id.as_uuid();
                match flips.get_mut(&id) {
                    Some(0) => {
                        p.status = ProjectStatus::Archived;
                    }
                    Some(left) => *left -= 1,
                    None => {}
                }
            }
        }
        Ok(self
            .known
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }

    async fn is_project_admin(&self, user: Uuid, project: Uuid) -> Result<bool, ProjectsError> {
        Ok(self.admins.lock().unwrap().contains(&(user, project)))
    }

    async fn memberships(&self, user: Uuid) -> Result<UserProjects, ProjectsError> {
        let on = *self.isolation_on.lock().unwrap();
        if !on {
            return Ok(UserProjects::default());
        }
        Ok(UserProjects {
            isolation_on: true,
            projects: self
                .members
                .lock()
                .unwrap()
                .get(&user)
                .cloned()
                .unwrap_or_default(),
        })
    }
}
