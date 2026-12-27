//! Editing a thread: title, autonomy, keep-awake and privacy (plan D9, D11, D19). The data
//! sources and the open-web toggle are gone (threads-ux-v2 D1, D4). The model, effort and fast
//! mode are checked against the catalog of the thread's place, never the caller's accounts
//! (OS5b-1 D5).

use std::collections::BTreeMap;

use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_threads_api::internal::DriverCommandBody;
use wrapt_threads_api::{
    Autonomy, Effort, FieldChange, Thread, ThreadAgent, ThreadKind, ThreadPatch, ThreadsError,
};

use super::catalog::{self, AgentCatalog};
use super::create::MODEL_UNAVAILABLE;
use super::options::{agent_label, autonomy_of};
use super::{Failure, Service, diff, invalid};
use crate::repo;

impl Service {
    pub(crate) async fn update_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        patch: ThreadPatch,
        expected: Option<Version>,
    ) -> Result<Thread, Failure> {
        let (mut row, caps) = self.locked(tx, cx, key).await?;
        self.writable(cx, &row, expected)?;
        if !caps.manages() {
            return Err(ThreadsError::Forbidden.into());
        }
        let model_change = patch.model.is_some() || patch.effort.is_some() || patch.fast.is_some();
        // A loop run always runs autonomous.
        if patch.autonomy == Some(Autonomy::Auto) && row.kind == ThreadKind::LoopRun {
            return Err(invalid("/autonomy", "A loop run always runs autonomous.").into());
        }
        // The run's model, autonomy and privacy are fixed by the run (AG6d plan D6).
        if patch.autonomy.is_some() || patch.private.is_some() || model_change {
            super::not_a_loop_run(&row)?;
        }
        if model_change && row.status.is_terminal() {
            return Err(super::conflict("The thread has ended.").into());
        }
        if (model_change || patch.autonomy == Some(Autonomy::Auto))
            && !super::model_controls_ok(tx, row.id).await?
        {
            return Err(ThreadsError::GuestOutdated.into());
        }
        // Back to Claude Code's own effort needs a driver that clears the earlier one:
        // its catalog knows no default effort to send instead.
        if patch.effort == Some(None)
            && row.effort.is_some()
            && row.agent == ThreadAgent::Claude
            && !super::effort_default_ok(tx, row.id).await?
        {
            return Err(ThreadsError::GuestOutdated.into());
        }
        // The catalog of the thread's place: the host's own listing on the host runner (D1).
        let catalog: AgentCatalog = if model_change {
            let place =
                catalog::place_of_thread(tx, &self.deps, row.id, row.platform_project_id).await?;
            catalog::catalog_of(tx, place, row.agent).await?
        } else {
            AgentCatalog::default()
        };
        let before = row.clone();
        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();

        if let Some(title) = patch.title.as_deref() {
            let title = title.trim();
            if title.is_empty() || title.chars().count() > 255 {
                return Err(invalid("/title", "The title must be 1 to 255 characters.").into());
            }
            title.clone_into(&mut row.title);
            // A chosen title is never replaced by the first message (plan D7).
            sqlx::query("UPDATE threads.thread SET untitled = false WHERE id = $1 AND untitled")
                .bind(row.id)
                .execute(&mut **tx)
                .await?;
        }
        if let Some(autonomy) = patch.autonomy {
            if !autonomy_of(row.agent).contains(&autonomy) {
                let message = super::create::autonomy_refusal(row.agent, autonomy);
                return Err(invalid("/autonomy", message).into());
            }
            row.autonomy = autonomy;
        }
        if let Some(model) = patch.model.as_deref() {
            // A new choice must be listed; a retired model is never chosen again.
            let spec = catalog
                .listed_model(model)
                .ok_or_else(|| invalid("/model", MODEL_UNAVAILABLE))?;
            // The running OpenCode agent holds only its vendor's key (OS5c-1).
            if row.agent == ThreadAgent::Opencode
                && super::create::opencode_vendor(model)
                    != super::create::opencode_vendor(&row.model)
            {
                let local = |model: &str| crate::pool::is_local_model(row.agent, model);
                let message = if local(model) || local(&row.model) {
                    super::create::OPENCODE_CROSS_LOCAL
                } else {
                    super::create::OPENCODE_CROSS_VENDOR
                };
                return Err(invalid("/model", message).into());
            }
            model.clone_into(&mut row.model);
            // A model without fast mode turns it off unless the patch says otherwise.
            if !spec.fast && patch.fast.is_none() {
                row.fast = false;
            }
        }
        if let Some(effort) = patch.effort {
            row.effort = effort;
        }
        if let Some(fast) = patch.fast {
            row.fast = fast;
        }
        if model_change {
            let spec = catalog
                .known(&row.model)
                .ok_or_else(|| invalid("/model", MODEL_UNAVAILABLE))?;
            // A thread on a retired model keeps running: its effort may go back to the model's
            // own and fast mode off, nothing else.
            if spec.retired {
                let message = format!(
                    "{} is no longer listed by {}; pick another model.",
                    spec.label,
                    agent_label(row.agent)
                );
                if matches!(patch.effort, Some(Some(_))) {
                    return Err(invalid("/effort", &message).into());
                }
                if patch.fast == Some(true) {
                    return Err(invalid("/fast", &message).into());
                }
            }
            if row.effort.is_some_and(|e| !spec.efforts.contains(&e)) {
                return Err(
                    invalid("/effort", "That effort is not available for the model.").into(),
                );
            }
            if patch.fast == Some(true) && !spec.fast {
                return Err(invalid("/fast", "Fast mode is not available for the model.").into());
            }
        }
        if row.fast && row.autonomy == Autonomy::Auto {
            return Err(if patch.autonomy == Some(Autonomy::Auto) {
                invalid("/autonomy", "Approve for me cannot be used with fast mode.")
            } else {
                invalid("/fast", "Fast mode cannot be used with Approve for me.")
            }
            .into());
        }
        if let Some(hours) = patch.keep_awake_hours {
            row.keep_awake_until = match hours {
                0 => None,
                1..=8 => Some(super::plus_hours(cx.now(), i64::from(hours))),
                _ => {
                    return Err(invalid("/keep_awake_hours", "Keep awake for 1 to 8 hours.").into());
                }
            };
        }
        if let Some(private) = patch.private {
            row.private = private;
        }

        diff(&mut changes, "title", &before.title, &row.title)?;
        diff(&mut changes, "model", &before.model, &row.model)?;
        diff(
            &mut changes,
            "effort",
            &before.effort.map(Effort::as_str),
            &row.effort.map(Effort::as_str),
        )?;
        diff(&mut changes, "fast", &before.fast, &row.fast)?;
        diff(
            &mut changes,
            "autonomy",
            &before.autonomy.as_str(),
            &row.autonomy.as_str(),
        )?;
        diff(
            &mut changes,
            "keep_awake_until",
            &before.keep_awake_until,
            &row.keep_awake_until,
        )?;
        diff(&mut changes, "private", &before.private, &row.private)?;

        let acl_changed = self.recompute_acl(tx, &mut row).await?;
        if changes.is_empty() && !acl_changed {
            return self.detail(tx, cx, &row).await;
        }
        repo::save(tx, cx, &mut row).await?;
        self.graph_update(tx, &row).await?;
        if row.status.has_driver()
            && (before.model != row.model || before.effort != row.effort || before.fast != row.fast)
        {
            // Fast mode must be off before auto is on, so the model change goes first. No chosen
            // effort is sent as the model's default when the catalog knows it (Codex), and as no
            // effort otherwise, which every current driver takes as the model's own default
            // (`effort_default_v1`), so the agent drops an earlier level.
            let effort = row.effort.or_else(|| {
                catalog
                    .known(&row.model)
                    .and_then(|spec| spec.default_effort)
            });
            self.enqueue_body(
                tx,
                cx,
                row.id,
                &DriverCommandBody::SetModel {
                    model: row.model.clone(),
                    effort,
                    fast: row.fast,
                },
            )
            .await?;
        }
        if before.autonomy != row.autonomy && row.status.has_driver() {
            // The live driver changes its permission mode (plan D10); a thread that has no
            // driver yet takes the new value from its binding.
            self.enqueue_body(
                tx,
                cx,
                row.id,
                &DriverCommandBody::SetPermissionMode { mode: row.autonomy },
            )
            .await?;
        }
        self.emit_updated(tx, &row, changes).await?;
        self.detail(tx, cx, &row).await
    }
}
