//! What a service does not check itself, because inside the server everybody who calls it is
//! trusted: whose names, kinds and projects a plugin may use.

use std::collections::HashMap;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, ProjectSet, Role};
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::remote::Lost;
use wrapt_files::FilesPrivacy;
use wrapt_files_api::{FilesError, OwnerErasure, RecordFiles};
use wrapt_graph::{Graph, Records, RecordsError, Resolution};
use wrapt_identity::{People, PeopleError, Person, PersonBrief};
use wrapt_projects_api::{ProjectDirectory, ProjectsError, ResolvedProject, UserProjects};
use wrapt_search_api::{SearchError, SearchRequest, SearchResults, SearchService};
use wrapt_shell::ShellRegistry;
use wrapt_shell_api::{
    GateOutcome, InboxDraft, InboxEvent, InboxService, Proposal, ProposalDraft, ProposalService,
    RaiseOutcome, SavedView, SavedViewReader, ShellError, Submitted,
};

use super::asker::{Accepted, Asker, Standing};

/// How many items one event may make.
const MOST_DRAFTS: usize = 50;
/// Of how many records the files are deleted in one call.
const MOST_OWNERS: usize = 100;

/// People as the caller sees them: a guest knows the members of their own groups.
pub(super) struct SeenPeople<'a> {
    pub people: &'a dyn People,
    pub cx: &'a Ctx,
}

impl SeenPeople<'_> {
    async fn seen(
        &self,
        ids: &[UserId],
    ) -> Result<Option<HashMap<UserId, PersonBrief>>, PeopleError> {
        if self.cx.principal().role != Role::Guest {
            return Ok(None);
        }
        self.people.names(self.cx, ids).await.map(Some)
    }
}

#[async_trait]
impl People for SeenPeople<'_> {
    async fn person(&self, id: UserId) -> Result<Option<Person>, PeopleError> {
        let seen = self.seen(&[id]).await?;
        if seen.is_some_and(|seen| !seen.contains_key(&id)) {
            return Ok(None);
        }
        self.people.person(id).await
    }

    async fn by_handle(&self, handles: &[&str]) -> Result<HashMap<String, UserId>, PeopleError> {
        let mut found = self.people.by_handle(handles).await?;
        let ids: Vec<UserId> = found.values().copied().collect();
        if let Some(seen) = self.seen(&ids).await? {
            found.retain(|_, id| seen.contains_key(id));
        }
        Ok(found)
    }

    async fn names(
        &self,
        cx: &Ctx,
        ids: &[UserId],
    ) -> Result<HashMap<UserId, PersonBrief>, PeopleError> {
        self.people.names(cx, ids).await
    }

    async fn principals_for(
        &self,
        _: &[UserId],
        _: PrincipalKind,
    ) -> Result<HashMap<UserId, Option<Principal>>, PeopleError> {
        Err(Lost::NotReached("rights are asked for by `people/rights`".to_owned()).into())
    }

    fn rights_changed(&self, _: UserId) {}
}

/// The projects that exist for the caller. The service answers about all of them.
pub(super) struct SeenProjects<'a> {
    pub projects: &'a dyn ProjectDirectory,
    /// Those that the caller hears of.
    pub known: &'a ProjectSet,
    /// Those where the caller works with the plugin.
    pub through: &'a ProjectSet,
}

#[async_trait]
impl ProjectDirectory for SeenProjects<'_> {
    async fn find(&self, key: &str) -> Result<Option<ResolvedProject>, ProjectsError> {
        let found = self.projects.find(key).await?;
        Ok(found.filter(|p| self.known.contains(p.project.id.as_uuid())))
    }

    async fn find_many(&self, ids: &[Uuid]) -> Result<Vec<ResolvedProject>, ProjectsError> {
        let mut found = self.projects.find_many(ids).await?;
        found.retain(|p| self.known.contains(p.project.id.as_uuid()));
        Ok(found)
    }

    async fn memberships(&self, user: Uuid) -> Result<UserProjects, ProjectsError> {
        let mut found = self.projects.memberships(user).await?;
        found.projects.retain(|p| self.through.contains(*p));
        Ok(found)
    }

    async fn is_project_admin(&self, user: Uuid, project: Uuid) -> Result<bool, ProjectsError> {
        Ok(self.through.contains(project) && self.projects.is_project_admin(user, project).await?)
    }
}

/// Saved views of the plugin's own lists.
pub(super) struct OwnViews<'a> {
    pub views: &'a dyn SavedViewReader,
    pub accepted: &'a Accepted,
}

#[async_trait]
impl SavedViewReader for OwnViews<'_> {
    async fn read(
        &self,
        cx: &Ctx,
        collection: &str,
        selector: &str,
    ) -> Result<Option<SavedView>, ShellError> {
        let own = collection
            .strip_prefix(&self.accepted.module)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'));
        if !own {
            return Err(ShellError::PolicyRefused(format!(
                "the list {collection} does not belong to this plugin"
            )));
        }
        self.views.read(cx, collection, selector).await
    }
}

/// Records, without the projects that the caller does not reach.
pub(super) struct SeenRecords<'a>(pub &'a dyn Records);

#[async_trait]
impl Records for SeenRecords<'_> {
    async fn resolve(&self, cx: &Ctx, refs: &[Ref]) -> Result<Vec<Resolution>, RecordsError> {
        let mut found = self.0.resolve(cx, refs).await?;
        let projects = &cx.principal().projects;
        for record in &mut found {
            record.project_id = record.project_id.filter(|p| projects.contains(*p));
            record.shared_project_ids.retain(|p| projects.contains(*p));
        }
        Ok(found)
    }
}

/// The files of the plugin's own records. What belongs to somebody else is not there for it.
pub(super) struct OwnFiles<'a> {
    pub files: &'a FilesPrivacy,
    pub accepted: &'a Accepted,
}

impl OwnFiles<'_> {
    async fn own(&self, cx: &Ctx, ids: &[Uuid], files: bool) -> Result<Vec<Uuid>, FilesError> {
        if ids.len() > MOST_OWNERS {
            let most = format!("ask for the files of {MOST_OWNERS} records at most");
            return Err(FilesError::Conflict(most));
        }
        let module = &self.accepted.module;
        self.files.of_module(cx, module, ids, files).await
    }
}

#[async_trait]
impl RecordFiles for OwnFiles<'_> {
    async fn erase(&self, cx: &Ctx, owners: &[Uuid]) -> Result<OwnerErasure, FilesError> {
        let own = self.own(cx, owners, false).await?;
        self.files.erase(cx, &own).await
    }

    async fn retire(&self, cx: &Ctx, file: Uuid) -> Result<OwnerErasure, FilesError> {
        if self.own(cx, &[file], true).await?.is_empty() {
            return Ok(OwnerErasure::default());
        }
        self.files.retire(cx, file).await
    }

    async fn is_image_of(
        &self,
        cx: &Ctx,
        file: Uuid,
        owner: &str,
        filename: &str,
    ) -> Result<bool, FilesError> {
        Ok(!self.own(cx, &[file], true).await?.is_empty()
            && self.files.is_image_of(cx, file, owner, filename).await?)
    }
}

/// The search, for the kinds of record that the plugin brings.
pub(super) struct OwnSearch<'a> {
    pub search: &'a dyn SearchService,
    /// The types of its records.
    pub kinds: Vec<&'static str>,
}

#[async_trait]
impl SearchService for OwnSearch<'_> {
    async fn query(&self, cx: &Ctx, req: SearchRequest) -> Result<SearchResults, SearchError> {
        // Without kinds it would be everything.
        let asked = req.kinds.as_deref().unwrap_or_default();
        if asked.is_empty() || !asked.iter().all(|kind| self.kinds.contains(&kind.as_str())) {
            return Err(SearchError::invalid(
                "/kinds",
                "a plugin searches its own kinds of record",
            ));
        }
        self.search.query(cx, req).await
    }
}

/// Proposals of the plugin's own kinds.
pub(super) struct OwnProposals<'a> {
    pub proposals: &'a dyn ProposalService,
    pub accepted: &'a Accepted,
    pub asker: &'a Asker,
}

impl OwnProposals<'_> {
    fn draft(&self, mut draft: ProposalDraft) -> Result<ProposalDraft, ShellError> {
        if !self.accepted.owns(&draft.kind) {
            return Err(ShellError::PolicyRefused(format!(
                "the kind {} does not belong to this plugin",
                draft.kind
            )));
        }
        if draft.reviewers.is_empty() {
            if self.asker.standing == Standing::Itself {
                return Err(ShellError::Invalid(
                    "name a reviewer: no person stands behind this proposal".to_owned(),
                ));
            }
            draft.reviewers = vec![self.asker.caller.principal.user_id];
        }
        Ok(draft)
    }
}

#[async_trait]
impl ProposalService for OwnProposals<'_> {
    async fn submit(&self, cx: &Ctx, draft: ProposalDraft) -> Result<Submitted, ShellError> {
        self.proposals.submit(cx, self.draft(draft)?).await
    }

    async fn gate(&self, cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        self.proposals.gate(cx, self.draft(draft)?).await
    }

    async fn get(&self, cx: &Ctx, key: &HumanKey) -> Result<Proposal, ShellError> {
        let found = self.proposals.get(cx, key).await?;
        if !self.accepted.owns(&found.kind) {
            return Err(ShellError::NotFound);
        }
        Ok(found)
    }
}

/// The Inbox, for items of the plugin's own types.
pub(super) struct OwnInbox<'a> {
    pub inbox: &'a dyn InboxService,
    pub registry: &'a ShellRegistry,
    pub graph: &'a Graph,
    pub records: &'a dyn Records,
    pub accepted: &'a Accepted,
    /// The caller with the rights they have through the plugin.
    pub reader: &'a Ctx,
    /// The name of a call that is done once.
    pub occurrence: Option<Uuid>,
}

impl OwnInbox<'_> {
    fn own_type(&self, type_id: &str) -> Result<(), ShellError> {
        match self.registry.spec_of(&self.accepted.module, type_id) {
            Some(_) => Ok(()),
            None => Err(ShellError::UnknownType(type_id.to_owned())),
        }
    }

    fn is_own_record(&self, reference: &Ref) -> bool {
        let Ref::Key(key) = reference else {
            return false;
        };
        let prefix = self.graph.registry().prefix(&key.key.prefix());
        prefix.is_some_and(|spec| spec.module == self.accepted.module)
    }

    /// Whether an item may be about what the draft names. The service does not ask: it looks the
    /// record up with every right, as for the server's own events, and checks the recipients only.
    async fn may_be_about(&self, draft: &InboxDraft) -> Result<bool, ShellError> {
        let projects = &self.reader.principal().projects;
        if draft.project_id.is_some_and(|p| !projects.contains(p)) {
            return Ok(false);
        }
        let Some(subject) = &draft.subject_ref else {
            return Ok(true);
        };
        if self.is_own_record(subject) {
            return Ok(true);
        }
        let found = self
            .records
            .resolve(self.reader, std::slice::from_ref(subject));
        let found = found
            .await
            .map_err(|_| ShellError::Unavailable("records".to_owned()))?;
        Ok(found.iter().any(|r| r.title.is_some()))
    }
}

#[async_trait]
impl InboxService for OwnInbox<'_> {
    async fn raise(&self, cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        self.own_type(&draft.type_id)?;
        if !self.may_be_about(&draft).await? {
            return Err(ShellError::Invalid(
                "the subject does not exist or cannot be read".to_owned(),
            ));
        }
        let occurrence = self.occurrence.ok_or(ShellError::Forbidden)?;
        self.inbox.raise_once(cx, occurrence, draft).await
    }

    async fn resolve(&self, cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        self.own_type(type_id)?;
        self.inbox.resolve(cx, type_id, dedupe_key).await
    }

    async fn on_event(
        &self,
        cx: &Ctx,
        event: InboxEvent,
        drafts: Vec<InboxDraft>,
        ends: Vec<String>,
    ) -> Result<RaiseOutcome, ShellError> {
        let types = drafts.iter().map(|d| &d.type_id).chain(&ends);
        for type_id in types {
            self.own_type(type_id)?;
        }
        if drafts.len() > MOST_DRAFTS {
            return Err(ShellError::TooLarge);
        }
        // An event that is read late can be about something that is gone. That ends the item, not
        // the plugin's reading of events.
        let (mut kept, mut dropped) = (Vec::new(), Vec::new());
        for draft in drafts {
            if self.may_be_about(&draft).await? {
                kept.push(draft);
            } else {
                dropped.extend(draft.recipients);
            }
        }
        let mut outcome = self.inbox.on_event(cx, event, kept, ends).await?;
        outcome.dropped.extend(dropped);
        Ok(outcome)
    }
}
