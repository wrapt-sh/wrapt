//! The composition root's answers for instance setup (OS6c plan C4, D8, D14, D15): the runner
//! and plugins step sources and the preset applier. The shell cannot depend on Threads or the
//! plugin service (ADR-0002), so the app implements the shell's traits over them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_plugins_api::{PluginState, PluginView, PluginsError, PluginsService};
use wrapt_shell::{
    EnvironmentProbe, PluginChange, PluginOutcome, Preset, PresetApplier, PresetReport, SetupProbe,
    SetupRegistry, SetupStepSource,
};
use wrapt_shell_api::ShellError;
use wrapt_threads::LateThreads;
use wrapt_threads::runner::local::MANAGED_PROFILE;
use wrapt_threads_api::{BucketStatus, LocalRunnerStatus};

/// The setup registry: the runner, AI accounts, plugins and mail steps and the preset applier.
pub(crate) fn registry(
    threads: LateThreads,
    plugins: Arc<dyn PluginsService>,
    mail: MailSource,
    environment: Arc<dyn EnvironmentProbe>,
    name: impl Fn() -> String + Send + Sync + 'static,
) -> SetupRegistry {
    let presets: &'static [Preset] = if crate::absent::is_module("tasks") {
        &wrapt_shell::CORE_PRESETS
    } else {
        &wrapt_shell::PRESETS
    };
    SetupRegistry::new()
        .presets(presets)
        .source(
            "runner",
            Arc::new(RunnerSource {
                threads: threads.clone(),
            }),
        )
        .source("ai", Arc::new(AiAccountsSource { threads }))
        .source("plugins", Arc::new(PluginsSource))
        .source("mail", Arc::new(mail))
        .applier(Arc::new(PluginPresets { plugins }))
        .environment(environment)
        .instance_name(name)
}

/// The runner step (ADR-0117, plan D15): `done` only when an **enabled** profile is the instance
/// default, the resolution `threads/impl/src/runner/resolve.rs` applies to a new thread. An
/// enabled profile that is not the default, an explicit "none" and a disabled default are
/// `todo`; the detail says why. Hidden while Threads is off or not started.
struct RunnerSource {
    threads: LateThreads,
}

#[async_trait]
impl SetupStepSource for RunnerSource {
    async fn probe(&self, cx: &Ctx, _step_id: &str) -> Option<SetupProbe> {
        let admin = self.threads.runner_admin()?;
        let list = admin.list_runners(cx).await.ok()?;
        let (done, detail) = match list.instance_default.as_deref() {
            Some(name) => match list.items.iter().find(|p| p.name == name) {
                Some(p) if p.enabled => (true, None),
                Some(_) => (
                    false,
                    Some(format!(
                        "The default runner `{name}` is disabled, so no thread can start."
                    )),
                ),
                None => (
                    false,
                    Some(format!(
                        "The default runner `{name}` does not exist, so no thread can start."
                    )),
                ),
            },
            None if list.items.iter().any(|p| p.enabled) => (
                false,
                Some(
                    "A runner is enabled but none is the instance default, so no thread can start."
                        .to_owned(),
                ),
            ),
            None => (
                false,
                Some("No runner is chosen yet, so no thread can start.".to_owned()),
            ),
        };
        // The managed local runner (OV2): an enabled profile is not a running controller. While it
        // is the default, only a running controller counts.
        let (done, detail) = match self.threads.local_runner() {
            Some(host) if done && list.instance_default.as_deref() == Some(MANAGED_PROFILE) => {
                managed_readiness(&host.state())
            }
            _ => (done, detail),
        };
        Some(SetupProbe {
            available: true,
            done,
            detail,
        })
    }
}

/// The runner step while the managed profile is the instance default: only `running` is done;
/// `starting`, `stopping`, `failed` and `off` are todo, with the reason in the detail.
pub(crate) fn managed_readiness(status: &LocalRunnerStatus) -> (bool, Option<String>) {
    wrapt_threads::runner::local::readiness(status)
}

/// The AI accounts step (OV1 A2): `done` when an enabled seat bucket holds a credential in a
/// usable state. `ok` and `cooling` are usable (a rate-limited bucket recovers by itself);
/// `disabled`, `draining` and `unhealthy` are not. Hidden while Threads is not started.
struct AiAccountsSource {
    threads: LateThreads,
}

#[async_trait]
impl SetupStepSource for AiAccountsSource {
    async fn probe(&self, cx: &Ctx, _step_id: &str) -> Option<SetupProbe> {
        let pool = self.threads.seat_pool()?;
        let buckets = pool.buckets(cx).await.ok()?;
        let done = buckets.iter().any(|b| {
            b.credential.is_some() && matches!(b.status, BucketStatus::Ok | BucketStatus::Cooling)
        });
        let detail = (!done).then(|| {
            if buckets.is_empty() {
                "No AI account is connected, so no thread can start.".to_owned()
            } else {
                "No AI account is enabled with a working credential, so no thread can start."
                    .to_owned()
            }
        });
        Some(SetupProbe {
            available: true,
            done,
            detail,
        })
    }
}

/// The plugins step (plugins and marketplaces): always available; it is `done` when an
/// administrator says so or applies a preset.
struct PluginsSource;

#[async_trait]
impl SetupStepSource for PluginsSource {
    async fn probe(&self, _cx: &Ctx, _step_id: &str) -> Option<SetupProbe> {
        Some(SetupProbe {
            available: true,
            done: false,
            detail: None,
        })
    }
}

/// The mail step (OS6j, D10): always available; `done` when the effective source is the server
/// configuration or the saved settings, so a person who skips it leaves mail off and the step
/// open on the checklist. The mail service is held weakly (the registry lives inside the shell
/// deps, which the platform also holds).
pub(crate) struct MailSource {
    mail: wrapt_mail::WeakMailHandle,
    settings: wrapt_settings::Settings,
    development: bool,
}

impl MailSource {
    pub(crate) fn new(platform: &crate::Platform) -> Self {
        Self {
            mail: platform.mail.downgrade(),
            settings: platform.settings.clone(),
            development: platform.env_name == crate::config::DEVELOPMENT,
        }
    }
}

#[async_trait]
impl SetupStepSource for MailSource {
    async fn probe(&self, _cx: &Ctx, _step_id: &str) -> Option<SetupProbe> {
        use crate::mail_settings::{Source, source_of};
        let source = self.mail.upgrade().map_or(Source::Off, |mail| {
            source_of(&mail, &self.settings, self.development)
        });
        let (done, detail) = match source {
            Source::Config => (true, Some("Set in the server configuration.".to_owned())),
            Source::Settings => (true, Some("Saved in the instance settings.".to_owned())),
            Source::Off => (
                false,
                Some("Mail is off: invite and reset links are copied by hand.".to_owned()),
            ),
        };
        Some(SetupProbe {
            available: true,
            done,
            detail,
        })
    }
}

/// Applies a preset through the plugin service (plan D14): `desired` is the preset's plugins,
/// everything they transitively require and every core plugin. Plugins are enabled requires-first
/// and the other enabled, non-core plugins are disabled dependents-first, so one application
/// reaches the final set and a second changes nothing. Core plugins are never touched.
struct PluginPresets {
    plugins: Arc<dyn PluginsService>,
}

fn outcome(id: &str, outcome: PluginChange, reason: Option<String>) -> PluginOutcome {
    PluginOutcome {
        id: id.to_owned(),
        outcome,
        reason,
    }
}

/// The ids of `all` ordered so that every plugin comes after the plugins it requires (ties by id,
/// so the order is the same every time). A cycle cannot occur (the plugin service refuses it);
/// should one appear, the members are appended by id.
fn requires_first(all: &BTreeMap<&str, &PluginView>) -> Vec<String> {
    let mut order = Vec::new();
    let mut seen = BTreeSet::new();
    fn visit<'a>(
        id: &'a str,
        all: &BTreeMap<&'a str, &'a PluginView>,
        seen: &mut BTreeSet<&'a str>,
        order: &mut Vec<String>,
    ) {
        if !seen.insert(id) {
            return;
        }
        if let Some(view) = all.get(id) {
            for dep in &view.requires {
                visit(dep.as_str(), all, seen, order);
            }
            order.push(id.to_owned());
        }
    }
    for id in all.keys() {
        visit(id, all, &mut seen, &mut order);
    }
    order
}

#[async_trait]
impl PresetApplier for PluginPresets {
    async fn apply(&self, cx: &Ctx, preset: &Preset) -> Result<PresetReport, ShellError> {
        let views = self.plugins.list(cx).await.map_err(|e| match e {
            PluginsError::Forbidden => ShellError::Forbidden,
            other => ShellError::Internal(other.to_string()),
        })?;
        let all: BTreeMap<&str, &PluginView> = views.iter().map(|v| (v.id.as_str(), v)).collect();
        let order = requires_first(&all);
        let mut report = PresetReport::default();

        // The closure: what the preset lists plus what those require, and core.
        let mut desired: BTreeSet<&str> = all
            .values()
            .filter(|v| v.core)
            .map(|v| v.id.as_str())
            .collect();
        let mut stack: Vec<&str> = Vec::new();
        for id in preset.plugins {
            if all.contains_key(id) {
                stack.push(id);
            } else {
                report.plugins.push(outcome(
                    id,
                    PluginChange::Skipped,
                    Some("not installed on this instance".to_owned()),
                ));
            }
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            desired.insert(id);
            if let Some(view) = all.get(id) {
                stack.extend(view.requires.iter().map(String::as_str));
            }
        }

        // Enable, requires first.
        for id in &order {
            let view = all[id.as_str()];
            if view.core || !desired.contains(id.as_str()) {
                continue;
            }
            if view.state == PluginState::Enabled {
                report
                    .plugins
                    .push(outcome(id, PluginChange::Unchanged, None));
                continue;
            }
            match self.plugins.enable(cx, id).await {
                Ok(_) => report
                    .plugins
                    .push(outcome(id, PluginChange::Enabled, None)),
                Err(e) => {
                    report
                        .plugins
                        .push(outcome(id, PluginChange::Skipped, Some(e.to_string())));
                }
            }
        }
        // Disable the rest, dependents first (the reverse of requires-first). A preset is about the
        // plugins that come with the server: one that an administrator installed stays as it is.
        for id in order.iter().rev() {
            let view = all[id.as_str()];
            if view.core || view.program.is_some() || desired.contains(id.as_str()) {
                continue;
            }
            if view.state != PluginState::Enabled {
                report
                    .plugins
                    .push(outcome(id, PluginChange::Unchanged, None));
                continue;
            }
            match self.plugins.disable(cx, id).await {
                Ok(_) => report
                    .plugins
                    .push(outcome(id, PluginChange::Disabled, None)),
                Err(e) => {
                    report
                        .plugins
                        .push(outcome(id, PluginChange::Skipped, Some(e.to_string())));
                }
            }
        }
        // Core plugins are reported, never touched.
        for id in &order {
            if all[id.as_str()].core {
                report.plugins.push(outcome(
                    id,
                    PluginChange::Skipped,
                    Some("a core plugin never changes state".to_owned()),
                ));
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_ai_step_is_hidden_while_threads_is_not_started() {
        let cx = Ctx::system("setup_sources", wrapt_testkit::manual_clock());
        let source = AiAccountsSource {
            threads: LateThreads::new(),
        };
        assert_eq!(source.probe(&cx, "ai").await, None);
    }

    #[test]
    fn the_managed_runner_is_done_only_when_it_runs() {
        use wrapt_threads_api::LocalRunnerState::{Failed, Off, Running, Starting, Stopping};
        let at = |state, err: Option<&str>| {
            managed_readiness(&LocalRunnerStatus {
                state,
                last_error: err.map(str::to_owned),
            })
        };
        assert_eq!(at(Running, None), (true, None));
        for state in [Starting, Stopping, Off] {
            let (done, detail) = at(state, None);
            assert!(!done && detail.is_some(), "{state:?}");
        }
        let (done, detail) = at(Failed, Some("the controller exited with code 1"));
        assert!(!done);
        assert!(
            detail
                .unwrap()
                .contains("the controller exited with code 1")
        );
    }
}
