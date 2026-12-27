//! A stand-in for the CRM (C6): the matching calls Meetings makes, scripted by the test, and the
//! meetings feed that records the facts it was sent. Every other CRM method is not used by
//! Meetings.
#![allow(dead_code, clippy::unwrap_used, clippy::too_many_arguments)]

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_crm_api::*;

type Hook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// What a test scripts and reads.
#[derive(Default)]
pub struct FakeCrm {
    /// The answer of the next and every following `match_participants`.
    pub answer: Mutex<Option<Result<Matches, CrmError>>>,
    /// Persons by address, as `resolve_person` finds them: `(key, name)`.
    pub persons: Mutex<HashMap<String, (String, String)>>,
    /// Every `match_participants` request, in order.
    pub requests: Mutex<Vec<MatchRequest>>,
    /// Runs once inside the next `match_participants`, before it answers (a change during the call).
    pub during_match: Mutex<Option<Hook>>,
    /// Every `add_suggestion`: the domain, the input and the caller.
    pub added: Mutex<Vec<(String, AddSuggestion, UserId)>>,
    /// Every `ignore_suggestion`: the domain and the caller.
    pub ignored: Mutex<Vec<(String, UserId)>>,
    /// The error `add_suggestion` and `ignore_suggestion` answer with.
    pub decide_error: Mutex<Option<CrmError>>,
    /// The facts the feed received.
    pub facts: Mutex<Vec<MeetingFact>>,
    /// Errors the feed answers with, one per call, before it accepts again.
    pub feed_errors: Mutex<Vec<CrmError>>,
}

pub fn company(key: &str, name: &str) -> EntityRef {
    EntityRef {
        key: key.to_owned(),
        name: name.to_owned(),
    }
}

/// A match with `companies` (key, name, relationship, participants) and the first as primary.
pub fn matches(companies: &[(&str, &str, Option<Relationship>, u32)]) -> Matches {
    Matches {
        persons: Vec::new(),
        companies: companies
            .iter()
            .map(|(k, n, r, p)| MatchedCompany {
                company: company(k, n),
                relationship: *r,
                participants: *p,
                has_open_deal: false,
            })
            .collect(),
        primary_company: companies.first().map(|(k, n, _, _)| company(k, n)),
        suggestions: Vec::new(),
    }
}

/// A match naming `persons` and one company.
pub fn matches_with_persons(
    persons: &[(&str, &str)],
    companies: &[(&str, &str, Option<Relationship>, u32)],
) -> Matches {
    let mut m = matches(companies);
    m.persons = persons.iter().map(|(k, n)| company(k, n)).collect();
    m
}

fn stub_company(name: &str) -> Company {
    let user = Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_0001);
    let by = json!({"user_id": user, "via": {"type": "user", "user_id": user}});
    serde_json::from_value(json!({
        "id": Uuid::from_u128(0x0192_0000_0000_7000_8000_0000_0000_00c1),
        "key": "C-1", "ref": "C-1", "number": 1, "version": 1,
        "created_at": "2026-10-20T09:00:00Z", "updated_at": "2026-10-20T09:00:00Z",
        "created_by": by, "updated_by": by, "deleted_at": null,
        "url": "/crm/companies/C-1", "name": name, "status": "active", "owner_id": null,
        "website": null, "source": null, "origin": "meeting", "relationship": null,
        "custom": {}, "fields": {}, "domains": [], "deal": null, "deals": [], "contacts": [],
        "summary": null, "pii_masked": false
    }))
    .unwrap()
}

impl FakeCrm {
    pub fn answer(&self, answer: Result<Matches, CrmError>) {
        *self.answer.lock().unwrap() = Some(answer);
    }
    pub fn person(&self, email: &str, key: &str, name: &str) {
        self.persons
            .lock()
            .unwrap()
            .insert(email.to_owned(), (key.to_owned(), name.to_owned()));
    }
    pub fn requests(&self) -> Vec<MatchRequest> {
        self.requests.lock().unwrap().clone()
    }
    pub fn facts(&self) -> Vec<MeetingFact> {
        self.facts.lock().unwrap().clone()
    }
    pub fn feed_fails(&self, errors: Vec<CrmError>) {
        *self.feed_errors.lock().unwrap() = errors;
    }
    pub fn during_match(&self, hook: impl FnOnce() -> BoxFuture<'static, ()> + Send + 'static) {
        *self.during_match.lock().unwrap() = Some(Box::new(hook));
    }
}

#[async_trait]
impl MeetingFeed for FakeCrm {
    async fn apply(&self, _cx: &Ctx, fact: MeetingFact) -> Result<FeedOutcome, CrmError> {
        let failure = {
            let mut errors = self.feed_errors.lock().unwrap();
            if errors.is_empty() {
                None
            } else {
                Some(errors.remove(0))
            }
        };
        if let Some(e) = failure {
            return Err(e);
        }
        self.facts.lock().unwrap().push(fact);
        Ok(FeedOutcome::Applied)
    }
}

#[async_trait]
impl CrmService for FakeCrm {
    async fn match_participants(
        &self,
        _cx: &Ctx,
        request: MatchRequest,
    ) -> Result<Matches, CrmError> {
        self.requests.lock().unwrap().push(request);
        let hook = self.during_match.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        self.answer
            .lock()
            .unwrap()
            .clone()
            .unwrap_or(Err(CrmError::Disabled))
    }

    async fn resolve_person(
        &self,
        _cx: &Ctx,
        email: &str,
        _display_name: Option<&str>,
        _create: CreatePolicy,
    ) -> Result<PersonResolution, CrmError> {
        let found = self.persons.lock().unwrap().get(email).cloned();
        Ok(PersonResolution {
            person: found.map(|(k, n)| company(&k, &n)),
            company: None,
            rule: MatchRule::NoMatch,
            created: false,
        })
    }

    async fn add_suggestion(
        &self,
        cx: &Ctx,
        domain: &str,
        input: AddSuggestion,
    ) -> Result<Company, CrmError> {
        if let Some(e) = self.decide_error.lock().unwrap().clone() {
            return Err(e);
        }
        let name = input.name.clone().unwrap_or_else(|| domain.to_owned());
        self.added
            .lock()
            .unwrap()
            .push((domain.to_owned(), input, cx.principal().user_id));
        Ok(stub_company(&name))
    }

    async fn ignore_suggestion(&self, cx: &Ctx, domain: &str) -> Result<(), CrmError> {
        if let Some(e) = self.decide_error.lock().unwrap().clone() {
            return Err(e);
        }
        self.ignored
            .lock()
            .unwrap()
            .push((domain.to_owned(), cx.principal().user_id));
        Ok(())
    }

    async fn pipelines(&self, _cx: &Ctx) -> Result<Vec<Pipeline>, CrmError> {
        unimplemented!("pipelines is not used by Meetings")
    }

    async fn pipeline_currencies(
        &self,
        _cx: &Ctx,
    ) -> Result<Vec<wrapt_crm_api::PipelineCurrency>, CrmError> {
        unimplemented!("pipeline_currencies is not used by Meetings")
    }

    async fn pipeline(&self, _cx: &Ctx, _slug: &str) -> Result<Pipeline, CrmError> {
        unimplemented!("pipeline is not used by Meetings")
    }

    async fn update_pipeline(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _patch: PipelinePatch,
        _expected: Option<Version>,
    ) -> Result<Pipeline, CrmError> {
        unimplemented!("update_pipeline is not used by Meetings")
    }

    async fn rename_stage(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _stage: &str,
        _input: RenameStage,
    ) -> Result<Pipeline, CrmError> {
        unimplemented!("rename_stage is not used by Meetings")
    }

    async fn board(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _q: Option<&str>,
        _limit_per_stage: Option<u32>,
    ) -> Result<Board, CrmError> {
        unimplemented!("board is not used by Meetings")
    }

    async fn pipeline_summary(
        &self,
        _cx: &Ctx,
        _slug: &str,
    ) -> Result<wrapt_crm_api::PipelineSummary, CrmError> {
        unimplemented!("pipeline_summary is not used by Meetings")
    }

    async fn board_column(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _stage: &str,
        _q: Option<&str>,
        _cursor: Option<&str>,
        _limit: Option<u32>,
    ) -> Result<BoardColumn, CrmError> {
        unimplemented!("board_column is not used by Meetings")
    }

    async fn fields(
        &self,
        _cx: &Ctx,
        _entity: Option<FieldEntity>,
    ) -> Result<Vec<CustomFieldDefinition>, CrmError> {
        unimplemented!("fields is not used by Meetings")
    }

    async fn create_company(&self, _cx: &Ctx, _input: CreateCompany) -> Result<Company, CrmError> {
        unimplemented!("create_company is not used by Meetings")
    }

    async fn company(&self, _cx: &Ctx, _key: &str) -> Result<Company, CrmError> {
        unimplemented!("company is not used by Meetings")
    }

    async fn update_company(
        &self,
        _cx: &Ctx,
        _key: &str,
        _patch: CompanyPatch,
        _expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        unimplemented!("update_company is not used by Meetings")
    }

    async fn delete_company(
        &self,
        _cx: &Ctx,
        _key: &str,
        _expected: Option<Version>,
    ) -> Result<(), CrmError> {
        unimplemented!("delete_company is not used by Meetings")
    }

    async fn restore_company(&self, _cx: &Ctx, _key: &str) -> Result<Company, CrmError> {
        unimplemented!("restore_company is not used by Meetings")
    }

    async fn add_domain(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: AddDomain,
        _expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        unimplemented!("add_domain is not used by Meetings")
    }

    async fn remove_domain(
        &self,
        _cx: &Ctx,
        _key: &str,
        _domain: &str,
        _expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        unimplemented!("remove_domain is not used by Meetings")
    }

    async fn add_contact(
        &self,
        _cx: &Ctx,
        _company: &str,
        _input: AddContact,
    ) -> Result<Contact, CrmError> {
        unimplemented!("add_contact is not used by Meetings")
    }

    async fn update_contact(
        &self,
        _cx: &Ctx,
        _company: &str,
        _person: &str,
        _patch: ContactPatch,
    ) -> Result<Contact, CrmError> {
        unimplemented!("update_contact is not used by Meetings")
    }

    async fn remove_contact(
        &self,
        _cx: &Ctx,
        _company: &str,
        _person: &str,
    ) -> Result<(), CrmError> {
        unimplemented!("remove_contact is not used by Meetings")
    }

    async fn timeline(
        &self,
        _cx: &Ctx,
        _company: &str,
        _kinds: &[String],
        _cursor: Option<&str>,
        _limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError> {
        unimplemented!("timeline is not used by Meetings")
    }

    async fn timeline_since(
        &self,
        _cx: &Ctx,
        _since: Option<Timestamp>,
        _kinds: &[String],
        _cursor: Option<&str>,
        _limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError> {
        unimplemented!("timeline_since is not used by Meetings")
    }

    async fn create_deal(&self, _cx: &Ctx, _input: CreateDeal) -> Result<Deal, CrmError> {
        unimplemented!("create_deal is not used by Meetings")
    }

    async fn deal(&self, _cx: &Ctx, _key: &str) -> Result<Deal, CrmError> {
        unimplemented!("deal is not used by Meetings")
    }

    async fn update_deal(
        &self,
        _cx: &Ctx,
        _key: &str,
        _patch: DealPatch,
        _expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        unimplemented!("update_deal is not used by Meetings")
    }

    async fn move_deal(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: MoveDeal,
        _expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        unimplemented!("move_deal is not used by Meetings")
    }

    async fn close_deal(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: CloseDeal,
        _expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        unimplemented!("close_deal is not used by Meetings")
    }

    async fn reopen_deal(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: ReopenDeal,
        _expected: Option<Version>,
    ) -> Result<Deal, CrmError> {
        unimplemented!("reopen_deal is not used by Meetings")
    }

    async fn set_next_action(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: SetNextAction,
    ) -> Result<Deal, CrmError> {
        unimplemented!("set_next_action is not used by Meetings")
    }

    async fn create_person(&self, _cx: &Ctx, _input: CreatePerson) -> Result<Person, CrmError> {
        unimplemented!("create_person is not used by Meetings")
    }

    async fn ensure_person(
        &self,
        _cx: &Ctx,
        _input: EnsurePerson,
    ) -> Result<EnsuredPerson, CrmError> {
        unimplemented!("ensure_person is not used by Meetings")
    }

    async fn person(&self, _cx: &Ctx, _key: &str) -> Result<Person, CrmError> {
        unimplemented!("person is not used by Meetings")
    }

    async fn update_person(
        &self,
        _cx: &Ctx,
        _key: &str,
        _patch: PersonPatch,
        _expected: Option<Version>,
    ) -> Result<Person, CrmError> {
        unimplemented!("update_person is not used by Meetings")
    }

    async fn resolve(
        &self,
        _cx: &Ctx,
        _email: Option<&str>,
        _domain: Option<&str>,
    ) -> Result<Resolution, CrmError> {
        unimplemented!("resolve is not used by Meetings")
    }

    async fn resolve_company(
        &self,
        _cx: &Ctx,
        _domain_or_email: &str,
    ) -> Result<CompanyResolution, CrmError> {
        unimplemented!("resolve_company is not used by Meetings")
    }

    async fn suggestions(&self, _cx: &Ctx) -> Result<Vec<Suggestion>, CrmError> {
        unimplemented!("suggestions is not used by Meetings")
    }

    async fn set_override(
        &self,
        _cx: &Ctx,
        _input: SetMatchOverride,
    ) -> Result<MatchOverride, CrmError> {
        unimplemented!("set_override is not used by Meetings")
    }

    async fn remove_override(&self, _cx: &Ctx, _id: uuid::Uuid) -> Result<(), CrmError> {
        unimplemented!("remove_override is not used by Meetings")
    }

    async fn export(&self, _cx: &Ctx, _entity: ExportEntity) -> Result<String, CrmError> {
        unimplemented!("export is not used by Meetings")
    }
    async fn signal_rules(&self, _cx: &Ctx) -> Result<Vec<SignalRule>, CrmError> {
        unimplemented!("signal_rules is not used by Meetings")
    }

    async fn update_signal_rule(
        &self,
        _cx: &Ctx,
        _key: SignalRuleKey,
        _patch: PatchSignalRule,
        _expected: Option<Version>,
    ) -> Result<SignalRule, CrmError> {
        unimplemented!("update_signal_rule is not used by Meetings")
    }

    async fn signals(&self, _cx: &Ctx, _query: SignalQuery) -> Result<SignalPage, CrmError> {
        unimplemented!("signals is not used by Meetings")
    }

    async fn signal_count(
        &self,
        _cx: &Ctx,
        _state: SignalState,
        _owner: Option<String>,
    ) -> Result<u64, CrmError> {
        unimplemented!("signal_count is not used by Meetings")
    }

    async fn acknowledge_signal(&self, _cx: &Ctx, _id: uuid::Uuid) -> Result<Signal, CrmError> {
        unimplemented!("acknowledge_signal is not used by Meetings")
    }

    async fn follow_up_signal(
        &self,
        _cx: &Ctx,
        _id: uuid::Uuid,
        _input: FollowUpSignal,
    ) -> Result<Signal, CrmError> {
        unimplemented!("follow_up_signal is not used by Meetings")
    }

    async fn company_revenue(&self, _cx: &Ctx, _key: &str) -> Result<CompanyRevenue, CrmError> {
        unimplemented!("company_revenue is not used by Meetings")
    }

    async fn company_accounts(&self, _cx: &Ctx, _key: &str) -> Result<Vec<AccountLink>, CrmError> {
        unimplemented!("company_accounts is not used by Meetings")
    }

    async fn link_account(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: LinkAccount,
    ) -> Result<AccountLink, CrmError> {
        unimplemented!("link_account is not used by Meetings")
    }

    async fn unlink_account(
        &self,
        _cx: &Ctx,
        _key: &str,
        _account_ref: &str,
    ) -> Result<(), CrmError> {
        unimplemented!("unlink_account is not used by Meetings")
    }

    async fn merge_preview_company(
        &self,
        _cx: &Ctx,
        _key: &str,
        _into: &str,
    ) -> Result<MergePreview, CrmError> {
        unimplemented!("merge_preview_company is not used by Meetings")
    }

    async fn merge_company(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: MergeCompany,
        _expected: Option<Version>,
    ) -> Result<Company, CrmError> {
        unimplemented!("merge_company is not used by Meetings")
    }

    async fn merge_preview_person(
        &self,
        _cx: &Ctx,
        _key: &str,
        _into: &str,
    ) -> Result<MergePreview, CrmError> {
        unimplemented!("merge_preview_person is not used by Meetings")
    }

    async fn merge_person(
        &self,
        _cx: &Ctx,
        _key: &str,
        _input: MergePerson,
        _expected: Option<Version>,
    ) -> Result<Person, CrmError> {
        unimplemented!("merge_person is not used by Meetings")
    }
}
