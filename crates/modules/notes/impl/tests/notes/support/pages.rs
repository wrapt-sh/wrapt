//! Helpers for the page tests: spaces, members and pages through the real service.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_notes_api::{
    AddMember, CreateNote, CreateSpace, MoveNote, Note, NotesError, Space, SpaceKind, SpaceRole,
};

use super::{ADMIN, Fx, user};

impl Fx {
    /// A project the registry knows (a row of `projects.project`, which the new project columns'
    /// foreign keys point at) and the directory resolves.
    pub async fn add_project(&self, slug: &str, name: &str) -> Uuid {
        let id = self.directory.add(slug, name);
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(slug)
            .bind(name)
            .execute(self.test.admin())
            .await
            .unwrap();
        id
    }

    /// Turns `projects.isolation` on or off (the guarded workspace setting the projects module
    /// owns; the fake registry cannot write it, so the row is written directly).
    pub async fn isolation(&self, on: bool) {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('projects.isolation', $1, 1, $2, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                version = settings.value.version + 1",
        )
        .bind(serde_json::json!(on))
        .bind(serde_json::json!({"type": "user", "user_id": user(ADMIN)}))
        .bind(wrapt_core::time::Clock::now(&*self.clock))
        .execute(self.test.admin())
        .await
        .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// A workspace space created by the organisation admin.
    pub async fn workspace(&self, name: &str) -> Space {
        let cx = self.cx_of(ADMIN).await;
        self.service
            .create_space(
                &cx,
                CreateSpace {
                    name: name.to_owned(),
                    icon: None,
                    kind: SpaceKind::Workspace,
                    default_role: None,
                    default_agent_policy: None,
                    project: None,
                },
            )
            .await
            .unwrap()
    }

    /// A restricted space created by `by`, who becomes its admin.
    pub async fn restricted(&self, by: u128, name: &str) -> Space {
        let cx = self.cx_of(by).await;
        self.service
            .create_space(
                &cx,
                CreateSpace {
                    name: name.to_owned(),
                    icon: None,
                    kind: SpaceKind::Restricted,
                    default_role: None,
                    default_agent_policy: None,
                    project: None,
                },
            )
            .await
            .unwrap()
    }

    /// Adds `target` to `space` with `role`, acting as the admin who created it (`by`).
    pub async fn member(&self, space: &Space, by: u128, target: u128, role: SpaceRole) {
        let cx = self.cx_of(by).await;
        self.service
            .add_member(
                &cx,
                space.id,
                AddMember {
                    user_id: user(target),
                    role,
                },
            )
            .await
            .unwrap();
    }

    /// A top-level page.
    pub async fn note(&self, by: u128, space: &Space, title: &str) -> Note {
        self.child(by, space, None, title).await
    }

    /// A page under `parent`.
    pub async fn child(&self, by: u128, space: &Space, parent: Option<&Note>, title: &str) -> Note {
        let cx = self.cx_of(by).await;
        self.service
            .create(&cx, create(space, parent, title))
            .await
            .unwrap()
    }

    /// Creates, expecting a refusal.
    pub async fn note_err(&self, by: u128, input: CreateNote) -> NotesError {
        let cx = self.cx_of(by).await;
        self.service.create(&cx, input).await.unwrap_err()
    }

    /// Moves a page.
    pub async fn move_to(
        &self,
        by: u128,
        note: &Note,
        input: MoveNote,
    ) -> Result<Note, NotesError> {
        let cx = self.cx_of(by).await;
        self.service.move_note(&cx, &note.key, input).await
    }

    /// The pages of a space as `(key, title, parent key)` in tree order, as `by` sees them.
    pub async fn outline(&self, by: u128, space: &Space) -> Vec<(String, String, Option<String>)> {
        let cx = self.cx_of(by).await;
        self.service
            .tree(&cx, space.id)
            .await
            .unwrap()
            .into_iter()
            .map(|n| (n.key, n.title, n.parent))
            .collect()
    }

    /// The raw page row.
    pub async fn row(&self, note: &Note) -> (String, Option<Uuid>, bool, i64) {
        sqlx::query_as(
            "SELECT rank, parent_id, deleted_at IS NOT NULL, version FROM notes.note WHERE id = $1",
        )
        .bind(note.id.as_uuid())
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
}

/// A create request for a page titled `title`.
pub fn create(space: &Space, parent: Option<&Note>, title: &str) -> CreateNote {
    CreateNote {
        space_id: space.id,
        parent: parent.map(|p| p.key.clone()),
        title: Some(title.to_owned()),
        icon: None,
        markdown: None,
        attach_to: Vec::new(),
        after: None,
        before: None,
        idempotency_key: None,
        project: None,
    }
}

/// A move request that only sets the parent.
pub fn under(parent: &Note) -> MoveNote {
    MoveNote {
        parent: Some(Some(parent.key.clone())),
        ..MoveNote::default()
    }
}

/// A move request to the top level of `space`.
pub fn to_space(space: &Space, confirm: bool) -> MoveNote {
    MoveNote {
        parent: Some(None),
        space_id: Some(space.id),
        confirm_visibility_change: confirm,
        ..MoveNote::default()
    }
}

impl Fx {
    /// Inserts `n` live child rows under `parent` by SQL (no graph entities, no documents): for
    /// the subtree-size limits. Numbers start high so they never collide with allocated keys.
    pub async fn bulk_children(&self, space: &Space, parent: &Note, n: i64) {
        let via = serde_json::to_value(wrapt_core::actor::Actor::User {
            user_id: user(ADMIN),
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO notes.note (id, number, visibility, acl_principals, space_id, parent_id,
                rank, title, owner_id, created_at, created_by, created_via, updated_at, updated_by,
                updated_via)
             SELECT gen_random_uuid(), 1000000 + g, $5, $6, $1, $2, 'b' || lpad(g::text, 6, '0'),
                'Bulk', $3, now(), $3, $4, now(), $3, $4
             FROM generate_series(1, $7::int) g",
        )
        .bind(space.id.as_uuid())
        .bind(parent.id.as_uuid())
        .bind(user(ADMIN).as_uuid())
        .bind(via)
        .bind("org")
        .bind(Vec::<Uuid>::new())
        .bind(i32::try_from(n).unwrap())
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// Runs the `notes.housekeeping` job once on the fixture's clock and returns the report.
    pub async fn run_housekeeping(&self) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_jobs::JobDraft;
        let cx = wrapt_core::Ctx::system("notes.tests.jobs", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_notes::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(
                &mut tx,
                JobDraft::new("notes.housekeeping", &serde_json::json!({})),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.drain().await
    }

    /// What the sweeper does for Notes: `expire` with the default cutoffs of the `notes.trash`
    /// and `notes.agent_edit` rules as of the fixture clock and no legal hold.
    pub async fn sweep(&self) -> wrapt_privacy_api::ExpireReport {
        self.try_sweep().await.unwrap()
    }

    /// [`Fx::sweep`] with the `notes.trash` retention set to `days` days.
    pub async fn sweep_trash_after(&self, days: i64) -> wrapt_privacy_api::ExpireReport {
        self.try_sweep_trash_after(Some(days)).await.unwrap()
    }

    /// [`Fx::sweep`], returning the handler's error.
    pub async fn try_sweep(
        &self,
    ) -> Result<wrapt_privacy_api::ExpireReport, wrapt_privacy_api::PrivacyError> {
        self.try_sweep_trash_after(None).await
    }

    /// [`Fx::try_sweep`] with the `notes.trash` retention set to `days` days instead of its default
    /// (shorter than the restore window, so a page can be due and still restorable).
    pub async fn try_sweep_trash_after(
        &self,
        days: Option<i64>,
    ) -> Result<wrapt_privacy_api::ExpireReport, wrapt_privacy_api::PrivacyError> {
        use std::sync::Arc;
        use wrapt_notes::collab::DocOps;
        use wrapt_privacy_api::{Cutoffs, Enforcement, LegalHolds, PrivacyCtx, PrivacyHandler};
        let handler = Arc::new(wrapt_notes::NotesPrivacy::new(
            self.deps.clone(),
            DocOps::queue_only(
                self.deps.db.clone(),
                self.deps.clock.clone(),
                std::time::Duration::from_secs(1),
            ),
        ));
        let entry = wrapt_notes::privacy_entry(handler.clone(), 90);
        let now = wrapt_core::time::Clock::now(self.clock.as_ref());
        let mut cutoffs = Cutoffs {
            now,
            before: entry
                .retention
                .iter()
                .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
                .filter_map(|r| r.default.cutoff_from(now).map(|c| (r.key.to_owned(), c)))
                .collect(),
            holds: LegalHolds::empty(),
        };
        if let Some(days) = days {
            let at = now
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(24 * days))
                .unwrap();
            cutoffs.before.insert(
                "notes.trash".to_owned(),
                wrapt_core::time::Timestamp::from_jiff(at),
            );
        }
        let cx = PrivacyCtx::system("notes", self.clock.clone(), LegalHolds::empty(), None);
        handler.expire(&cx, &cutoffs).await
    }

    /// Runs every pending job on the fixture's manual clock (delayed jobs move the clock to
    /// their due time) and returns the report.
    pub async fn drain(&self) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
        drain_until_idle(
            &self.jobs,
            self.test.db(),
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// Runs the jobs that are due now without moving the clock.
    pub async fn drain_now(&self) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
        drain_until_idle(&self.jobs, self.test.db(), DrainOptions::new())
            .await
            .unwrap()
    }
}
