//! What a plugin that is a program of its own may ask of Wrapt: `/_core/v0`.
//!
//! Almost every path is a method of a contract that modules inside the server use too, at
//! `/_core/v0/<contract>/<method>`. The program on the other side may be broken or hostile, so
//! each call passes three questions before a service hears of it:
//!
//! 1. Is the method offered, and did an administrator accept the permission for it? ([`offered`])
//! 2. Who asks, and what may they see through this plugin? ([`asker`])
//! 3. Do the names in the arguments belong to the plugin? ([`guards`])
//!
//! An answer can get lost after Wrapt did the work, and then the plugin asks again. A call that
//! would be done twice takes a key ([`Once`]).

mod actor;
mod asker;
#[cfg(feature = "bundled-plugins")]
mod directory;
mod guards;
mod offered;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use tokio::sync::Semaphore;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::PrincipalKind;
use wrapt_core::remote::{Lost, Unserved};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx, ErrorCode, HasErrorCode as _};
use wrapt_files::FilesPrivacy;
use wrapt_files_api::{
    FilesService, RemoteFilesService, RemoteRecordFiles, serve_files_service, serve_record_files,
};
use wrapt_graph::{Graph, Records, RemoteRecords, serve_records};
use wrapt_identity::{Identity, RemotePeople, serve_people};
use wrapt_integrations_api::domain::{GithubApi, RemoteGithubApi, serve_github_api};
use wrapt_plugin_link::server::refuse;
use wrapt_plugin_link::wire::{AskRights, CORE, WriteSetting};
use wrapt_plugin_link::{Caller, CallerOf, IdempotencyKey, MAX_BODY, Rights, Sealer};
use wrapt_plugin_sdk::manifest::Manifest;
use wrapt_plugins::{CoreSide, Offer, Plugins};
use wrapt_projects::Projects;
use wrapt_projects_api::{RemoteProjectDirectory, serve_project_directory};
use wrapt_search::{Search, SearchDeps};
use wrapt_search_api::{RemoteSearchService, SearchService, serve_search_service};
use wrapt_settings::{SettingPatch, Settings, SettingsError};
use wrapt_shell::ShellRegistry;
use wrapt_shell_api::{
    CommentCounts, InboxService, ProposalService, RemoteCommentCounts, RemoteInboxService,
    RemoteProposalService, RemoteSavedViewReader, RemoteTimeZones, SavedViewReader, TimeZones,
    serve_comment_counts, serve_inbox_service, serve_proposal_service, serve_saved_view_reader,
    serve_time_zones,
};

use self::asker::{Accepted, Asker, MOST_PLUGINS, way_ends};
use self::guards::{
    OwnFiles, OwnInbox, OwnProposals, OwnSearch, OwnViews, SeenPeople, SeenProjects, SeenRecords,
};
use crate::Platform;
use crate::actor::IdentityActorGuard;

/// How many questions of one plugin are answered at once. Each holds one or two of the server's
/// database connections, of which there are 30.
const AT_ONCE: usize = 6;
/// The same for questions in which Wrapt asks the plugin in turn. They have places of their own:
/// the plugin's questions in between must find one.
const ASKING_BACK_AT_ONCE: usize = 3;
/// How long a question waits for its turn.
const TURN: Duration = Duration::from_secs(5);
/// How long an answer may take.
const TIME: Duration = Duration::from_secs(20);
/// The longest arguments of a question that carries only names and ids.
const SHORT: usize = 256 * 1024;
/// The most people in one question about rights.
const MOST_PEOPLE: usize = 500;
/// The code when the plugin that answers a contract is off or not there.
const UNAVAILABLE: &str = "plugin_unavailable";

/// Why a question has no answer.
#[derive(Debug)]
pub(super) struct Refused {
    status: StatusCode,
    code: &'static str,
    detail: String,
}

impl Refused {
    fn new(code: ErrorCode, detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::from_u16(code.status()).unwrap_or(StatusCode::FORBIDDEN),
            code: code.as_str(),
            detail: detail.into(),
        }
    }

    fn off(contract: &str) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: UNAVAILABLE,
            detail: format!("No plugin that is on provides {contract}."),
        }
    }
}

impl From<Unserved> for Refused {
    fn from(problem: Unserved) -> Self {
        let code = match problem {
            Unserved::NoSuchMethod => ErrorCode::NotFound,
            Unserved::Unreadable(_) => ErrorCode::MalformedRequest,
            Unserved::Unwritable(_) => ErrorCode::Internal,
        };
        Self::new(code, problem.to_string())
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        refuse(self.status, self.code, &self.detail)
    }
}

/// The review queue, the Inbox and the comments.
pub(super) struct Shell {
    registry: Arc<ShellRegistry>,
    proposals: Arc<dyn ProposalService>,
    inbox: Arc<dyn InboxService>,
    comments: Arc<dyn CommentCounts>,
}

/// What answers.
pub(super) struct Services {
    guard: IdentityActorGuard,
    identity: Identity,
    projects: Projects,
    clock: Arc<dyn Clock>,
    zones: Arc<dyn TimeZones>,
    files: Arc<dyn FilesService>,
    record_files: FilesPrivacy,
    search: Arc<dyn SearchService>,
    github: Arc<dyn GithubApi>,
    views: Arc<dyn SavedViewReader>,
    graph: Graph,
    records: Arc<dyn Records>,
    shell: Option<Shell>,
    settings: Settings,
    plugins: Plugins,
    gate: crate::plugin_gate::PluginGate,
    #[cfg(feature = "bundled-plugins")]
    directory: wrapt_directory::DirectoryReader,
}

/// `/_core/v0` for every plugin.
#[derive(Clone)]
pub(crate) struct Core(Arc<Services>);

impl Core {
    /// Without `shell` there are no proposals, no Inbox and no comments.
    pub(crate) fn new(platform: &Platform, shell: Option<&Arc<ShellRegistry>>) -> Self {
        let gate = platform.plugin_gate.clone();
        let hidden = gate.clone();
        Self(Arc::new(Services {
            guard: IdentityActorGuard::new(platform.identity.clone()),
            identity: platform.identity.clone(),
            projects: platform.projects.clone(),
            clock: platform.clock.clone(),
            zones: wrapt_shell::time_zones(
                platform.db.clone(),
                platform.identity.clone(),
                platform.zone_cache.clone(),
            ),
            files: wrapt_files::service(platform.files_deps()),
            record_files: FilesPrivacy::new(platform.files_deps()),
            search: {
                let hidden = gate.clone();
                let search = Search::new(SearchDeps {
                    db: platform.db.clone(),
                    graph: platform.graph.clone(),
                    projects: Some(Arc::new(platform.projects.clone())),
                });
                Arc::new(search.with_hidden_modules(Arc::new(move || hidden.disabled_modules())))
            },
            github: platform.github_api(),
            views: wrapt_shell::saved_view_reader(platform.db.clone()),
            graph: platform.graph.clone(),
            records: wrapt_graph::records(
                platform.db.clone(),
                platform.graph.clone(),
                Arc::new(move || hidden.disabled_modules()),
            ),
            shell: shell.map(|registry| {
                let services = crate::modules::shell::services(platform, registry);
                Shell {
                    registry: registry.clone(),
                    proposals: services.proposals(),
                    inbox: services.inbox(),
                    comments: wrapt_shell::comment_counts(services.comments()),
                }
            }),
            settings: platform.settings.clone(),
            plugins: platform.plugins.clone(),
            gate,
            #[cfg(feature = "bundled-plugins")]
            directory: wrapt_directory::DirectoryReader::new(platform.db.clone()),
        }))
    }
}

/// One plugin's way in.
struct Door {
    services: Arc<Services>,
    accepted: Accepted,
    sealer: Sealer,
    asks: Semaphore,
    asks_back: Semaphore,
}

impl CoreSide for Core {
    fn router(&self, manifest: &Manifest, sealer: &Sealer) -> Router {
        Router::new()
            .route(&format!("{CORE}/actor/resolve"), post(resolve_actor))
            .route(
                &format!("{CORE}/contract/{{contract}}/{{method}}"),
                post(ask_plugin),
            )
            .route(&format!("{CORE}/{{contract}}/{{method}}"), post(ask))
            .layer(DefaultBodyLimit::max(MAX_BODY))
            .with_state(Arc::new(Door {
                services: self.0.clone(),
                accepted: Accepted::of(manifest),
                sealer: sealer.clone(),
                asks: Semaphore::new(AT_ONCE),
                asks_back: Semaphore::new(ASKING_BACK_AT_ONCE),
            }))
    }
}

/// Waits for a turn and answers, both for a limited time.
async fn in_turn<T>(
    places: &Semaphore,
    answer: impl Future<Output = Result<T, Refused>>,
) -> Result<T, Refused> {
    let Ok(Ok(_place)) = tokio::time::timeout(TURN, places.acquire()).await else {
        return Err(Refused::new(
            ErrorCode::RateLimited,
            "The plugin asks too many questions at once.",
        ));
    };
    tokio::time::timeout(TIME, answer)
        .await
        .unwrap_or_else(|_| {
            Err(Refused {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "timeout",
                detail: "The answer took too long. What was asked for may have been done."
                    .to_owned(),
            })
        })
}

async fn resolve_actor(
    State(door): State<Arc<Door>>,
    body: Bytes,
) -> Result<axum::Json<wrapt_plugin_link::wire::ResolvedActor>, Refused> {
    let question = input(&body)?;
    let answer = actor::resolve(&door.services, &door.sealer, question);
    in_turn(&door.asks, answer).await.map(axum::Json)
}

fn input<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
    let input = wrapt_core::wire::from_slice(body);
    input.map_err(|e| Refused::new(ErrorCode::MalformedRequest, e.to_string()))
}

fn json(answer: &impl Serialize) -> Result<Vec<u8>, Refused> {
    serde_json::to_vec(answer).map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))
}

fn answered(body: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/json")], body).into_response()
}

async fn ask(
    State(door): State<Arc<Door>>,
    Path((contract, method)): Path<(String, String)>,
    who: Option<CallerOf>,
    IdempotencyKey(key): IdempotencyKey,
    body: Bytes,
) -> Result<Response, Refused> {
    let offered = offered::find(&contract, &method).ok_or_else(|| {
        let detail = format!("Plugins cannot ask {contract}/{method}.");
        Refused::new(ErrorCode::NotFound, detail)
    })?;
    door.accepted.allows(offered.needs)?;
    let places = if offered.asks_back {
        &door.asks_back
    } else {
        if body.len() > SHORT {
            return Err(Refused::new(
                ErrorCode::PayloadTooLarge,
                "The question is too long.",
            ));
        }
        &door.asks
    };
    let answer = async {
        let asker = door.asker(who).await?;
        let once = if offered.takes_key {
            let for_whom = json(&asker.caller.actor)?;
            let call = [&for_whom, contract.as_bytes(), method.as_bytes(), &body];
            Some(Once::of(&door.accepted.plugin, key, &call)?)
        } else {
            None
        };
        door.answer(&asker, offered, once, &body).await
    };
    in_turn(places, answer).await.map(answered)
}

async fn ask_plugin(
    State(door): State<Arc<Door>>,
    Path((contract, method)): Path<(String, String)>,
    who: Option<CallerOf>,
    IdempotencyKey(key): IdempotencyKey,
    body: Bytes,
) -> Result<Response, Refused> {
    let Some(version) = door.accepted.contracts.get(&contract).copied() else {
        return Err(Refused::new(
            ErrorCode::Forbidden,
            format!("The plugin's manifest does not use the contract {contract}."),
        ));
    };
    let answer = async {
        let asker = door.asker(who).await?;
        // The plugin that answers keeps its first answer, for the same caller only.
        let for_whom = json(&asker.caller.actor)?;
        let once = Once::of(&door.accepted.plugin, key, &[&for_whom])?;
        door.answer_of_plugin(&asker, once, &contract, version, &method, &body)
            .await
    };
    in_turn(&door.asks_back, answer).await.map(answered)
}

/// The name under which a call is done once. It says which plugin asks, so nobody can take the name
/// of somebody else's call.
#[derive(Debug, Clone, Copy)]
struct Once([u8; 32]);

impl Once {
    /// The name of a call that `plugin` makes with `key`, which `parts` belong to as well.
    fn of(plugin: &str, key: Option<String>, parts: &[&[u8]]) -> Result<Self, Refused> {
        let key = key.ok_or_else(|| {
            Refused::new(
                ErrorCode::PreconditionRequired,
                "Send an Idempotency-Key with this call.",
            )
        })?;
        let mut hash = Sha256::new();
        for part in [plugin.as_bytes(), key.as_bytes()].iter().chain(parts) {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        Ok(Self(hash.finalize().into()))
    }

    fn id(self) -> Uuid {
        let mut id = [0; 16];
        id.copy_from_slice(&self.0[..16]);
        uuid::Builder::from_custom_bytes(id).into_uuid()
    }

    fn key(self) -> String {
        let hex = self.0.iter().map(|byte| format!("{byte:02x}"));
        format!("contract:{}", hex.collect::<String>())
    }
}

impl Door {
    async fn asker(&self, who: Option<CallerOf>) -> Result<Asker, Refused> {
        let caller: Option<Caller> = who.map(|w| w.caller);
        let now = self.services.clock.now();
        Asker::of(&self.services, &self.accepted, caller, now).await
    }

    async fn answer(
        &self,
        asker: &Asker,
        offered: &offered::Offered,
        once: Option<Once>,
        arguments: &[u8],
    ) -> Result<Vec<u8>, Refused> {
        let (s, accepted) = (&*self.services, &self.accepted);
        let method = offered.method;
        let cx = asker.cx(s)?;
        let answer = match offered.contract {
            _ if (offered.contract, method) == offered::RIGHTS => {
                return self.rights(input(arguments)?).await;
            }
            _ if (offered.contract, method) == offered::WRITE_SETTING => {
                return self.write_setting(input(arguments)?).await;
            }
            RemotePeople::CONTRACT => {
                let people = SeenPeople {
                    people: &s.identity,
                    cx: &cx,
                };
                serve_people(&people, &cx, method, arguments).await
            }
            RemoteTimeZones::CONTRACT => serve_time_zones(&*s.zones, &cx, method, arguments).await,
            RemoteProjectDirectory::CONTRACT => {
                let projects = SeenProjects {
                    projects: &s.projects,
                    known: asker.projects(),
                    through: &asker.caller.principal.projects,
                };
                serve_project_directory(&projects, &cx, method, arguments).await
            }
            RemoteFilesService::CONTRACT => {
                serve_files_service(&*s.files, &cx, method, arguments).await
            }
            RemoteGithubApi::CONTRACT => serve_github_api(&*s.github, &cx, method, arguments).await,
            RemoteSavedViewReader::CONTRACT => {
                let views = OwnViews {
                    views: &*s.views,
                    accepted,
                };
                serve_saved_view_reader(&views, &cx, method, arguments).await
            }
            RemoteRecords::CONTRACT => {
                let cx = asker.cx_for_titles(s)?;
                serve_records(&SeenRecords(&*s.records), &cx, method, arguments).await
            }
            RemoteRecordFiles::CONTRACT => {
                let files = OwnFiles {
                    files: &s.record_files,
                    accepted,
                };
                serve_record_files(&files, &self.cx_of_plugin()?, method, arguments).await
            }
            RemoteCommentCounts::CONTRACT => {
                let counts = &*s.shell()?.comments;
                serve_comment_counts(counts, &cx, method, arguments).await
            }
            RemoteSearchService::CONTRACT => {
                let registry = s.graph.registry();
                let specs = accepted.prefixes.iter().filter_map(|p| registry.prefix(p));
                let search = OwnSearch {
                    search: &*s.search,
                    kinds: specs.map(|spec| spec.entity_type).collect(),
                };
                serve_search_service(&search, &cx, method, arguments).await
            }
            RemoteProposalService::CONTRACT => {
                let proposals = OwnProposals {
                    proposals: &*s.shell()?.proposals,
                    accepted,
                    asker,
                };
                let cx = asker.cx_for_writing(s, accepted)?;
                serve_proposal_service(&proposals, &cx, method, arguments).await
            }
            RemoteInboxService::CONTRACT => {
                let shell = s.shell()?;
                let inbox = OwnInbox {
                    inbox: &*shell.inbox,
                    registry: &shell.registry,
                    graph: &s.graph,
                    records: &*s.records,
                    accepted,
                    reader: &cx,
                    occurrence: once.map(Once::id),
                };
                serve_inbox_service(&inbox, &self.cx_of_plugin()?, method, arguments).await
            }
            _ => Err(Unserved::NoSuchMethod),
        };
        Ok(answer?)
    }

    /// Wrapt does something of its own on the word of the plugin: with every right, and written
    /// down as the plugin's.
    fn cx_of_plugin(&self) -> Result<Ctx, Refused> {
        let system = Ctx::system("plugins.asks", self.services.clock.clone());
        let caller = Caller {
            actor: Actor::Integration {
                user_id: wrapt_core::principal::SYSTEM_USER_ID,
                integration: format!("plugin:{}", self.accepted.plugin),
            },
            ..Caller::of(&system)
        };
        let cx = caller.ctx(self.services.clock.clone());
        cx.map_err(|e| Refused::new(ErrorCode::Internal, e.to_string()))
    }

    /// What people may see through the plugin, for telling them about a change of a record.
    async fn rights(&self, question: AskRights) -> Result<Vec<u8>, Refused> {
        let s = &self.services;
        if question.ids.len() > MOST_PEOPLE {
            return Err(Refused::new(
                ErrorCode::PayloadTooLarge,
                format!("Ask for the rights of at most {MOST_PEOPLE} people."),
            ));
        }
        let ids: Vec<UserId> = question.ids.into_iter().map(UserId::from_uuid).collect();
        let found = s
            .identity
            .principals_for(&ids, PrincipalKind::Session)
            .await;
        let found = found.map_err(|e| {
            tracing::error!(error = %e, "the rights of people cannot be read");
            Refused::new(e.error_code(), "The rights cannot be read.")
        })?;
        let mut rights: HashMap<Uuid, Rights> = HashMap::new();
        for (id, principal) in found {
            if let Some(principal) = principal {
                let through = s.through(&self.accepted, &principal).await?;
                rights.insert(id.as_uuid(), Rights::of(&through));
            }
        }
        json(&rights)
    }

    async fn write_setting(&self, change: WriteSetting) -> Result<Vec<u8>, Refused> {
        let key = change.key;
        if !self.accepted.settings.contains(&key) {
            return Err(Refused::new(
                ErrorCode::Forbidden,
                format!("{key} is not a setting of this plugin."),
            ));
        }
        let (cx, patch) = (self.cx_of_plugin()?, SettingPatch::Merge(change.patch));
        match self.services.settings.update(&cx, &key, patch, None).await {
            Ok(view) => json(&view.effective),
            Err(SettingsError::Validation(problems)) => {
                let problems: Vec<String> = problems.iter().map(|p| p.message.clone()).collect();
                Err(Refused::new(
                    ErrorCode::ValidationFailed,
                    problems.join("; "),
                ))
            }
            Err(error) => {
                tracing::warn!(%error, key, "a plugin's setting was not written");
                Err(Refused::new(
                    error.error_code(),
                    "The setting was not written.",
                ))
            }
        }
    }

    /// The answer of another plugin, or of a part of this server that is one.
    async fn answer_of_plugin(
        &self,
        asker: &Asker,
        once: Once,
        contract: &str,
        version: u32,
        method: &str,
        arguments: &[u8],
    ) -> Result<Vec<u8>, Refused> {
        let plugins = &self.services.plugins;
        let programs = plugins.process_plugins();
        if programs.is_some_and(|p| p.provider(contract, version).is_some()) {
            // The other plugin hears who asks with the rights they have through this one, and that
            // a caller was only named. It offers the methods that others may call itself.
            let way = &asker.caller.principal.came_through;
            if way.len() >= MOST_PLUGINS {
                return Err(way_ends(way));
            }
            let passed = plugins.carrier(version);
            let (key, arguments) = (once.key(), arguments.to_vec());
            let passed = passed.pass_on(&asker.caller, contract, method, arguments, key);
            return passed.await.map_err(|lost| match lost {
                Lost::NotReached(_) => Refused::off(contract),
                Lost::NoAnswer(why) => Refused {
                    status: StatusCode::BAD_GATEWAY,
                    code: "no_answer",
                    detail: why,
                },
                Lost::Refused { code, message } => Refused::new(code, message),
            });
        }
        let built_in = offered::BUILT_IN.iter();
        let mut built_in = built_in.filter(|(name, v, _)| *name == contract && *v == version);
        let Some((_, _, methods)) = built_in.next() else {
            return Err(Refused::off(contract));
        };
        if !methods.contains(&method) {
            let detail = format!("Plugins cannot ask {contract}/{method}.");
            return Err(Refused::new(ErrorCode::NotFound, detail));
        }
        if !self.services.gate.module_enabled(contract) {
            return Err(Refused::off(contract));
        }
        self.answer_of_directory(asker, method, arguments).await
    }

    #[cfg(feature = "bundled-plugins")]
    async fn answer_of_directory(
        &self,
        asker: &Asker,
        method: &str,
        arguments: &[u8],
    ) -> Result<Vec<u8>, Refused> {
        let (reads, cx) = (&self.services.directory, asker.cx(&self.services)?);
        let answer = wrapt_directory_api::serve_directory_reads(reads, &cx, method, arguments);
        directory::without_contacts(method, answer.await?, &asker.caller.principal.projects)
    }

    #[cfg(not(feature = "bundled-plugins"))]
    async fn answer_of_directory(&self, _: &Asker, _: &str, _: &[u8]) -> Result<Vec<u8>, Refused> {
        Err(Refused::off("directory"))
    }
}

impl Services {
    fn shell(&self) -> Result<&Shell, Refused> {
        self.shell.as_ref().ok_or_else(|| {
            Refused::new(
                ErrorCode::ServiceUnavailable,
                "This process of Wrapt has no review queue, no Inbox and no comments.",
            )
        })
    }

    /// An installed plugin that is a program of its own.
    fn program(&self, id: &str) -> Option<Offer> {
        let offers = self.plugins.process_plugins()?.offers();
        offers.iter().find(|o| o.id == id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_a_call_of_one_plugin() {
        let of = |plugin: &str, key: &str, parts: &[&[u8]]| {
            let once = Once::of(plugin, Some(key.to_owned()), parts);
            once.ok().unwrap().key()
        };
        let first = of("tasks", "k", &[b"maya", b"x"]);
        assert_eq!(of("tasks", "k", &[b"maya", b"x"]), first);
        for other in [
            of("boards", "k", &[b"maya", b"x"]),
            of("tasks", "l", &[b"maya", b"x"]),
            of("tasks", "k", &[b"tom", b"x"]),
            of("tasks", "k", &[b"may", b"ax"]),
        ] {
            assert_ne!(other, first);
        }
        assert!(Once::of("tasks", None, &[]).is_err());
    }
}
