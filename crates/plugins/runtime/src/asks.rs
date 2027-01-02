//! What the plugin can ask of Wrapt, as the same traits the server's own modules use.
//!
//! [`Host::people`] and the others give a client each. A method that takes the [`Ctx`] asks for
//! whoever is in it. One that takes none asks for the caller of the request or job that the code
//! runs in, and for the plugin itself when there is none, such as in a consumer or in a task of its
//! own. Wrapt answers with what that caller may see, and only when the manifest asks for the
//! permission and an administrator accepted it:
//!
//! | Client | Permission |
//! |---|---|
//! | [`people`](Host::people), [`time_zones`](Host::time_zones) | `people:read` |
//! | [`projects`](Host::projects) | `projects:read` |
//! | [`files`](Host::files): `list_for_owner` | `files:read`, and the scope of the record's module |
//! | [`github`](Host::github) | `github:read` |
//! | [`saved_views`](Host::saved_views) of the plugin's own lists | `views:read` |
//! | [`records`](Host::records) | `links:read` |
//! | [`record_files`](Host::record_files) of the plugin's own records | `files:write` |
//! | [`comment_counts`](Host::comment_counts) | `comments:read` |
//! | [`search`](Host::search): `query` for the plugin's own kinds of record | `search:read` |
//! | [`proposals`](Host::proposals) of the plugin's own kinds | `review:write`; `get` needs `review:read` |
//! | [`inbox`](Host::inbox) for items of the plugin's own types | `inbox:write` |
//! | [`write_setting`](Host::write_setting) | the key in `permissions.settings` |
//! | [`contracts`](Host::contracts) of other plugins | the contract in `uses.contracts` |
//!
//! Every other method of these traits is refused.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::refs::Ref;
use wrapt_core::remote::{Call, Carried, Carrier, Lost};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_files_api::{FilesService, RecordFiles, RemoteFilesService, RemoteRecordFiles};
use wrapt_graph::{AskWrapt, MOST_REFS, Records, RecordsError, RemoteRecords, Resolution};
use wrapt_identity::{People, PeopleError, Person, PersonBrief, RemotePeople};
use wrapt_integrations_api::domain::{GithubApi, RemoteGithubApi};
use wrapt_plugin_link::wire::{AskRights, OFF, WriteSetting};
use wrapt_plugin_link::{LinkError, Rights};
use wrapt_projects_api::{ProjectDirectory, RemoteProjectDirectory};
use wrapt_search_api::{RemoteSearchService, SearchService};
use wrapt_settings::{ChangeSetting, SettingsError};
use wrapt_shell_api::{
    CommentCounts, InboxService, ProposalService, RemoteCommentCounts, RemoteInboxService,
    RemoteProposalService, RemoteSavedViewReader, RemoteTimeZones, SavedViewReader, TimeZones,
};

use crate::builder::Host;
use crate::core::Core;

/// How many people one question about rights names.
const PEOPLE_AT_ONCE: usize = 200;

tokio::task_local! {
    /// Whom the running code works for.
    static CALLER: Ctx;
}

/// Runs `work`, which is done for the caller of `cx`.
pub(crate) fn working_for<F: Future>(cx: Ctx, work: F) -> impl Future<Output = F::Output> {
    CALLER.scope(cx, work)
}

fn caller() -> Option<Ctx> {
    CALLER.try_with(Clone::clone).ok()
}

/// Brings the calls of a contract to Wrapt.
struct ToWrapt {
    core: Core,
    /// What stands before the name of the contract.
    path: &'static str,
}

impl Carrier for ToWrapt {
    fn carry<'a>(&'a self, call: Call<'a>) -> Carried<'a> {
        Box::pin(async move {
            let cx = call.cx.cloned().or_else(caller);
            let path = format!("{}{}/{}", self.path, call.contract, call.method);
            let sent = self.core.send(cx.as_ref(), &path, call.arguments.to_vec());
            let answer = sent.await.and_then(|answer| {
                if answer.status.is_success() {
                    return Ok(answer.body.to_vec());
                }
                let problem = answer.json::<()>().err();
                Err(problem.unwrap_or_else(|| LinkError::Broken(answer.status.to_string())))
            });
            answer.map_err(|error| {
                // Another plugin that is not there is no fault.
                let off = matches!(&error, LinkError::Refused { code, .. } if code == OFF);
                let lost = lost(error);
                if off {
                    tracing::debug!(path, error = %lost, "the other plugin is not there");
                } else {
                    tracing::warn!(path, error = %lost, "Wrapt gave no answer");
                }
                lost
            })
        })
    }
}

/// What certainly did not happen is told apart from what may have happened.
fn lost(error: LinkError) -> Lost {
    match error {
        LinkError::Unreachable(_) => Lost::NotReached(error.to_string()),
        LinkError::Refused {
            status,
            code,
            detail,
        } => match status {
            429 | 503 => Lost::NotReached(if code == OFF { detail } else { code }),
            400..500 => Lost::Refused {
                code: code.parse().unwrap_or(if status == 401 {
                    ErrorCode::Unauthenticated
                } else {
                    ErrorCode::Forbidden
                }),
                message: detail,
            },
            _ => Lost::NoAnswer(format!("{status} {code}")),
        },
        _ => Lost::NoAnswer(error.to_string()),
    }
}

/// What Wrapt shows of records, for the graph of the plugin. About the present caller Wrapt has the
/// last word. For everybody else the plugin asks for itself: then a title is a title, and a record
/// it may not see says nothing about the viewer.
pub(crate) fn records_for_the_graph(core: &Core) -> AskWrapt {
    let core = core.clone();
    Arc::new(move |viewer, refs| {
        let way = ToWrapt {
            core: core.clone(),
            path: "",
        };
        let its_own = caller().filter(|cx| cx.principal() == viewer);
        Box::pin(async move {
            let for_viewer = its_own.is_some();
            let cx = its_own.unwrap_or_else(|| way.core.itself());
            let records = RecordsOfWrapt(RemoteRecords::new(Arc::new(way)));
            let shown = records.resolve(&cx, &refs).await?;
            let shown = shown.into_iter();
            Ok(shown
                .map(|r| (for_viewer || r.title.is_some()).then_some(r))
                .collect())
        })
    })
}

/// How the plugin changes a setting of its own: Wrapt does it.
pub(crate) fn change_setting(core: &Core) -> ChangeSetting {
    let core = core.clone();
    Arc::new(move |key, patch| {
        let core = core.clone();
        Box::pin(async move {
            let change = WriteSetting { key, patch };
            let changed = core.ask(None, "settings/write", &change).await;
            changed.map_err(|error| SettingsError::Away(error.to_string()))
        })
    })
}

/// The people of Wrapt.
struct PeopleOfWrapt {
    far: RemotePeople,
    core: Core,
}

#[async_trait]
impl People for PeopleOfWrapt {
    async fn person(&self, id: UserId) -> Result<Option<Person>, PeopleError> {
        self.far.person(id).await
    }

    async fn by_handle(&self, handles: &[&str]) -> Result<HashMap<String, UserId>, PeopleError> {
        self.far.by_handle(handles).await
    }

    async fn names(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, PersonBrief>, PeopleError> {
        self.far.names(cx, ids).await
    }

    /// What people may see through this plugin, whatever `kind` is: with the scopes, data classes
    /// and projects of the plugin and no more.
    async fn principals_for(
        &self,
        ids: &[UserId],
        _: PrincipalKind,
    ) -> Result<HashMap<UserId, Option<Principal>>, PeopleError> {
        let mut all: HashMap<UserId, Option<Principal>> =
            ids.iter().map(|id| (*id, None)).collect();
        let cx = caller();
        for page in ids.chunks(PEOPLE_AT_ONCE) {
            let question = AskRights {
                ids: page.iter().map(UserId::as_uuid).collect(),
            };
            let answer = self.core.ask(cx.as_ref(), "people/rights", &question);
            let answer: HashMap<Uuid, Value> = answer.await.map_err(lost)?;
            for (id, rights) in answer {
                let rights = Rights::read(rights).map_err(|e| Lost::NoAnswer(e.to_string()))?;
                all.insert(UserId::from_uuid(id), Some(rights));
            }
        }
        Ok(all)
    }

    /// Only parts of the server contribute to what people may do.
    fn rights_changed(&self, _: UserId) {
        tracing::warn!("a plugin has no part in people's rights, so they did not change");
    }
}

/// Records, as many as the plugin likes: one question names a limited number.
struct RecordsOfWrapt(RemoteRecords);

#[async_trait]
impl Records for RecordsOfWrapt {
    async fn resolve(&self, cx: &Ctx, refs: &[Ref]) -> Result<Vec<Resolution>, RecordsError> {
        let mut all = Vec::with_capacity(refs.len());
        for page in refs.chunks(MOST_REFS) {
            all.extend(self.0.resolve(cx, page).await?);
        }
        Ok(all)
    }
}

impl Host {
    fn to_wrapt(&self, path: &'static str) -> Arc<dyn Carrier> {
        Arc::new(ToWrapt {
            core: self.core.clone(),
            path,
        })
    }

    /// The people of this Wrapt.
    #[must_use]
    pub fn people(&self) -> Arc<dyn People> {
        Arc::new(PeopleOfWrapt {
            far: RemotePeople::new(self.to_wrapt("")),
            core: self.core.clone(),
        })
    }

    /// The time zones of people.
    #[must_use]
    pub fn time_zones(&self) -> Arc<dyn TimeZones> {
        Arc::new(RemoteTimeZones::new(self.to_wrapt("")))
    }

    /// The projects, and who belongs to them. Whoever is asking also hears of their projects where
    /// the plugin is switched off, so a project that is found is not yet one to work in: ask
    /// `wrapt_authz::project_visible` with the caller, or look at their
    /// [`Principal::projects`](wrapt_core::principal::Principal::projects).
    #[must_use]
    pub fn projects(&self) -> Arc<dyn ProjectDirectory> {
        Arc::new(RemoteProjectDirectory::new(self.to_wrapt("")))
    }

    /// The files of records.
    #[must_use]
    pub fn files(&self) -> Arc<dyn FilesService> {
        Arc::new(RemoteFilesService::new(self.to_wrapt("")))
    }

    /// The files of the plugin's own records, for its own work on them: it deletes those of a
    /// record that is gone for good, or makes a picture of one anew. Ask with a system context.
    #[must_use]
    pub fn record_files(&self) -> Arc<dyn RecordFiles> {
        Arc::new(RemoteRecordFiles::new(self.to_wrapt("")))
    }

    /// How many comments the caller can read on the parts of a record.
    #[must_use]
    pub fn comment_counts(&self) -> Arc<dyn CommentCounts> {
        Arc::new(RemoteCommentCounts::new(self.to_wrapt("")))
    }

    /// What the caller finds among the plugin's records. Name their kinds in the question.
    #[must_use]
    pub fn search(&self) -> Arc<dyn SearchService> {
        Arc::new(RemoteSearchService::new(self.to_wrapt("")))
    }

    /// What the connected GitHub organization says.
    #[must_use]
    pub fn github(&self) -> Arc<dyn GithubApi> {
        Arc::new(RemoteGithubApi::new(self.to_wrapt("")))
    }

    /// The saved views of the plugin's lists.
    #[must_use]
    pub fn saved_views(&self) -> Arc<dyn SavedViewReader> {
        Arc::new(RemoteSavedViewReader::new(self.to_wrapt("")))
    }

    /// The titles of records, also of other plugins. Ask for all that a page needs in one call.
    #[must_use]
    pub fn records(&self) -> Arc<dyn Records> {
        Arc::new(RecordsOfWrapt(RemoteRecords::new(self.to_wrapt(""))))
    }

    /// The review queue.
    #[must_use]
    pub fn proposals(&self) -> Arc<dyn ProposalService> {
        Arc::new(RemoteProposalService::new(self.to_wrapt("")))
    }

    /// The Inbox. Items that follow from an event need no call: see
    /// [`PluginBuilder::inbox_describer`](crate::PluginBuilder::inbox_describer).
    #[must_use]
    pub fn inbox(&self) -> Arc<dyn InboxService> {
        Arc::new(RemoteInboxService::new(self.to_wrapt("")))
    }

    /// The way to the contracts of other plugins, for their clients: `Remote<Trait>::new`. When the
    /// plugin that answers is off, the call was not done ([`Lost::NotReached`]).
    #[must_use]
    pub fn contracts(&self) -> Arc<dyn Carrier> {
        self.to_wrapt("contract/")
    }

    /// Changes a setting of the plugin's own by a JSON Merge Patch and returns the new value. It
    /// is for what the plugin must change itself, such as a person's name in a list when that
    /// person is erased; everything else an administrator changes.
    ///
    /// # Errors
    /// The value does not fit the setting, or Wrapt cannot be reached.
    pub async fn write_setting(&self, key: &str, patch: Value) -> Result<Value, LinkError> {
        let change = WriteSetting {
            key: key.to_owned(),
            patch,
        };
        self.core.ask(None, "settings/write", &change).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_certainly_did_not_happen_counts_as_not_done() {
        let refused = |status, code: &str| {
            lost(LinkError::Refused {
                status,
                code: code.to_owned(),
                detail: "why".to_owned(),
            })
        };
        for (status, code) in [(503, "plugin_unavailable"), (429, "rate_limited")] {
            assert!(
                matches!(refused(status, code), Lost::NotReached(_)),
                "{code}"
            );
        }
        for (status, code) in [(504, "timeout"), (502, "no_answer"), (500, "internal")] {
            assert!(matches!(refused(status, code), Lost::NoAnswer(_)), "{code}");
        }
        for (status, code, is) in [
            (403, "forbidden", ErrorCode::Forbidden),
            (403, "actor_inactive", ErrorCode::Forbidden),
            (401, "caller_refused", ErrorCode::Unauthenticated),
            (404, "not_found", ErrorCode::NotFound),
        ] {
            let message = "why".to_owned();
            assert_eq!(refused(status, code), Lost::Refused { code: is, message });
        }
        let gone = LinkError::Unreachable("no socket".to_owned());
        assert!(matches!(lost(gone), Lost::NotReached(_)));
        let broken = LinkError::Broken("reset".to_owned());
        assert!(matches!(lost(broken), Lost::NoAnswer(_)));
    }

    #[tokio::test]
    async fn the_caller_goes_with_the_work_and_not_further() {
        assert!(caller().is_none());
        let clock: Arc<dyn wrapt_core::Clock> = Arc::new(wrapt_core::time::SystemClock);
        let cx = Ctx::system("counters.test", clock);
        let id = cx.request_id();
        let inside = working_for(cx, async { caller().map(|cx| cx.request_id()) });
        assert_eq!(inside.await, Some(id));
        assert!(caller().is_none());
    }
}
