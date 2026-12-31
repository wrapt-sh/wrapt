//! The CRM service boundary: people (REST, MCP, CLI) and the C4 and C6 matching calls. Lists use
//! the platform query compiler in the implementation crate.

use async_trait::async_trait;
use wrapt_core::{Ctx, Timestamp, Version};

use crate::{
    AccountLink, AddContact, AddDomain, AddSuggestion, Board, BoardColumn, CloseDeal, Company,
    CompanyBrief, CompanyPatch, CompanyResolution, CompanyRevenue, Contact, ContactPatch,
    CreateCompany, CreateDeal, CreatePerson, CreatePolicy, CrmError, CrmSeed, CrmSeedReport,
    CustomFieldDefinition, Deal, DealPatch, EnsurePerson, EnsuredPerson, ExportEntity, FieldEntity,
    FollowUpSignal, LinkAccount, LinkDeals, LinkDealsResult, MAX_COMPANY_BRIEFS, MatchOverride,
    MatchRequest, Matches, MergeCompany, MergePerson, MergePreview, MoveDeal, PatchSignalRule,
    Person, PersonPatch, PersonResolution, Pipeline, PipelinePatch, PipelineSummary,
    PricingPreview, PricingRule, RenameStage, ReopenDeal, Resolution, SetMatchOverride,
    SetNextAction, Signal, SignalPage, SignalQuery, SignalRule, SignalRuleKey, SignalState,
    StageHints, Suggestion, TimelinePage,
};

/// The CRM service; every method authorizes its own caller. In addition to the errors noted per
/// method, every call can return `Disabled` (kill switch) or `Unavailable` (dependency).
/// Agent writes require an expected version, follow the grant's `crm:write` policy and the
/// review floors, and never delete, restore, export, override or rename stages. Missing and
/// unreadable resources have the same `NotFound` result. Entities are addressed by key or id.
#[wrapt_core::contract]
#[async_trait]
pub trait CrmService: Send + Sync {
    /// All pipelines with their stages.
    ///
    /// # Errors
    /// `Disabled` or `Unavailable`.
    async fn pipelines(&self, cx: &Ctx) -> Result<Vec<Pipeline>, CrmError>;

    /// Each visible pipeline's slug with its project's currency (the pipeline stores none), for
    /// readers that group amounts by currency. The same visibility as [`Self::pipelines`].
    ///
    /// # Errors
    /// `Disabled` or `Unavailable`.
    async fn pipeline_currencies(&self, cx: &Ctx)
    -> Result<Vec<crate::PipelineCurrency>, CrmError>;

    /// One pipeline by slug.
    ///
    /// # Errors
    /// `NotFound`.
    async fn pipeline(&self, cx: &Ctx, slug: &str) -> Result<Pipeline, CrmError>;

    /// Admin: lead and lost reasons; audited.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (not an admin, always for agents), `Invalid`, `VersionConflict`.
    async fn update_pipeline(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: PipelinePatch,
        expected: Option<Version>,
    ) -> Result<Pipeline, CrmError>;

    /// Admin: what saving a pricing rule would change over the deals the caller can read; writes
    /// nothing.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (not an admin, always for agents), `Invalid`.
    async fn preview_pricing(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _rule: PricingRule,
    ) -> Result<PricingPreview, CrmError> {
        Err(CrmError::Unavailable)
    }

    /// Admin: links deals to a Stripe price the pipeline offers without changing any value;
    /// audited.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` (`price_not_offered`), `Unavailable` (the catalog).
    async fn link_deals(
        &self,
        _cx: &Ctx,
        _slug: &str,
        _input: LinkDeals,
    ) -> Result<LinkDealsResult, CrmError> {
        Err(CrmError::Unavailable)
    }

    /// The history hint of each open stage of a pipeline, over the deals the caller can read.
    /// Agents may read it; applying a hint is the admin edit of the stage probabilities.
    ///
    /// # Errors
    /// `NotFound`, `Disabled`.
    async fn stage_hints(&self, _cx: &Ctx, _slug: &str) -> Result<StageHints, CrmError> {
        Err(CrmError::Unavailable)
    }

    /// Admin: applies the CRM sections of a seed pack (OS7e): creates each pipeline by slug and
    /// each field definition by (entity, key) when it does not exist, in one transaction; never
    /// edits an existing one. An entry that `replaces` the pristine neutral row renames it in
    /// place instead (the same guard as the neutral-names migration: a pipeline `sales` named
    /// "Sales" at version 1, or the field `existing_customer` labelled "Existing customer", on an
    /// instance with no company, deal or CRM data to keep). Audited.
    ///
    /// # Errors
    /// `Forbidden` (not an admin, always for agents), `Invalid` (pointers `/pipelines/<i>…` and
    /// `/fields/<i>…`), `Disabled` or `Unavailable`.
    async fn apply_seed(&self, _cx: &Ctx, _seed: CrmSeed) -> Result<CrmSeedReport, CrmError> {
        Err(CrmError::Unavailable)
    }

    /// Members rename a stage; audited.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (always for agents), `Invalid` for 1 to 40 characters.
    async fn rename_stage(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        input: RenameStage,
    ) -> Result<Pipeline, CrmError>;

    /// The board with the first page of each column; `q` is the deal query DSL.
    ///
    /// # Errors
    /// `NotFound` for the pipeline, `Invalid` for a bad filter.
    async fn board(
        &self,
        cx: &Ctx,
        slug: &str,
        q: Option<&str>,
        limit_per_stage: Option<u32>,
    ) -> Result<Board, CrmError>;

    /// The per-stage counts and summed values of a pipeline without cards, for the CRM header and
    /// the Home panel: the board's column headers in a constant number of statements. The same
    /// visibility as the board.
    ///
    /// # Errors
    /// `NotFound` for the pipeline.
    async fn pipeline_summary(&self, cx: &Ctx, slug: &str) -> Result<PipelineSummary, CrmError>;

    /// The continuation of one column; the cursor is opaque and bound to the stage and `q`.
    ///
    /// # Errors
    /// `NotFound`, `Invalid` for a cursor that does not belong to this stage and filter.
    async fn board_column(
        &self,
        cx: &Ctx,
        slug: &str,
        stage: &str,
        q: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<BoardColumn, CrmError>;

    /// Custom field definitions.
    ///
    /// # Errors
    /// `Disabled` or `Unavailable`.
    async fn fields(
        &self,
        cx: &Ctx,
        entity: Option<FieldEntity>,
    ) -> Result<Vec<CustomFieldDefinition>, CrmError>;

    /// Creates a company, its domains and optionally its Inbound deal in one transaction.
    ///
    /// # Errors
    /// `Invalid` (pointer `/website`, `/name`), `Conflict { existing }` when a domain belongs to
    /// another live company, `Forbidden`.
    async fn create_company(&self, cx: &Ctx, input: CreateCompany) -> Result<Company, CrmError>;

    /// Reads a company by key or id.
    ///
    /// # Errors
    /// `NotFound`.
    async fn company(&self, cx: &Ctx, key: &str) -> Result<Company, CrmError>;

    /// The names of the companies among `keys` (`C-n` keys or ids) that the caller may read, as
    /// [`CompanyBrief`]s with `stage` and `relationship` left empty, in the order of the first
    /// asked key that names each. The batch variant of [`company`](Self::company): the same
    /// visibility, a merged key answered by its survivor, and a key that is malformed, unknown or
    /// unreadable omitted without a trace. The implementation reads all names in one statement;
    /// this default asks [`company`](Self::company) per key.
    ///
    /// # Errors
    /// `Invalid` for more than [`MAX_COMPANY_BRIEFS`] keys, `Disabled` while the CRM is off,
    /// `Unavailable` when the store fails.
    async fn company_names(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<Vec<CompanyBrief>, CrmError> {
        if keys.len() > MAX_COMPANY_BRIEFS {
            return Err(CrmError::Invalid(vec![wrapt_core::FieldError::new(
                "/keys",
                "invalid_value",
                "At most 500 companies per call.",
            )]));
        }
        let mut out: Vec<CompanyBrief> = Vec::new();
        for key in keys {
            match self.company(cx, key).await {
                Ok(company) => {
                    let asked = company
                        .redirected_from
                        .clone()
                        .unwrap_or(company.key.clone());
                    if !out
                        .iter()
                        .any(|b| b.redirected_from.as_ref().unwrap_or(&b.key) == &asked)
                    {
                        out.push(CompanyBrief {
                            id: company.id.as_uuid(),
                            key: company.key,
                            name: company.name,
                            stage: None,
                            relationship: None,
                            redirected_from: company.redirected_from,
                        });
                    }
                }
                Err(CrmError::NotFound | CrmError::Forbidden) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(out)
    }

    /// Merge patch.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `PreconditionRequired`.
    async fn update_company(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CompanyPatch,
        expected: Option<Version>,
    ) -> Result<Company, CrmError>;

    /// Soft-deletes the company and its deals; only its creator or an admin, never agents.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict`.
    async fn delete_company(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), CrmError>;

    /// Restores within 30 days.
    ///
    /// # Errors
    /// `NotFound` outside the window, `Forbidden`.
    async fn restore_company(&self, cx: &Ctx, key: &str) -> Result<Company, CrmError>;

    /// What merging company `key` into `into` would do: the differing fields with their
    /// defaults, the deal conflicts, the rows that move and the refusal, if any. Admin only.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`.
    async fn merge_preview_company(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, CrmError>;

    /// Merges company `key` (the loser) into `input.into` and returns the survivor. Admin only;
    /// an agent never applies a merge. `expected` is the loser's version.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` (self merge, unknown field, bad deal choice),
    /// `AlreadyMerged`, `MergeRefused` (`deleted`, `acl_mismatch`), `VersionConflict`.
    async fn merge_company(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergeCompany,
        expected: Option<Version>,
    ) -> Result<Company, CrmError>;

    /// What merging person `key` into `into` would do: the differing fields with their defaults,
    /// the rows that move and the refusal, if any. Admin only, with `dc:crm.pii` (the preview
    /// shows both sides' personal values).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`.
    async fn merge_preview_person(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, CrmError>;

    /// Merges person `key` (the loser) into `input.into` and returns the survivor. Admin only;
    /// an agent never applies a merge. `expected` is the loser's version.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` (self merge, unknown field), `AlreadyMerged`,
    /// `MergeRefused` (`deleted`, `erased`, `acl_mismatch`), `VersionConflict`.
    async fn merge_person(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergePerson,
        expected: Option<Version>,
    ) -> Result<Person, CrmError>;

    /// Adds a domain.
    ///
    /// # Errors
    /// `Invalid`, `Conflict { existing }`.
    async fn add_domain(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddDomain,
        expected: Option<Version>,
    ) -> Result<Company, CrmError>;

    /// Removes a domain.
    ///
    /// # Errors
    /// `NotFound`, `Invalid` when it is the only domain.
    async fn remove_domain(
        &self,
        cx: &Ctx,
        key: &str,
        domain: &str,
        expected: Option<Version>,
    ) -> Result<Company, CrmError>;

    /// Adds or creates a contact.
    ///
    /// # Errors
    /// `Invalid`, `Conflict { existing }` for an email held by another person, `Forbidden`
    /// without `dc:crm.pii`.
    async fn add_contact(
        &self,
        cx: &Ctx,
        company: &str,
        input: AddContact,
    ) -> Result<Contact, CrmError>;

    /// Changes a contact's role or flags.
    ///
    /// # Errors
    /// `NotFound`, `Invalid`.
    async fn update_contact(
        &self,
        cx: &Ctx,
        company: &str,
        person: &str,
        patch: ContactPatch,
    ) -> Result<Contact, CrmError>;

    /// Ends a contact's link to the company; the person stays.
    ///
    /// # Errors
    /// `NotFound`.
    async fn remove_contact(&self, cx: &Ctx, company: &str, person: &str) -> Result<(), CrmError>;

    /// The company timeline; `kinds` are `crm`, `meeting`, `task`, `note`.
    ///
    /// # Errors
    /// `NotFound`, `Invalid` for a bad cursor or kind.
    async fn timeline(
        &self,
        cx: &Ctx,
        company: &str,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError>;

    /// Timeline items of every company the viewer can read, newest first, optionally only those
    /// at or after `since` (the cross-company read of the `crm.timeline` tool).
    ///
    /// # Errors
    /// `Invalid` for a bad cursor or kind.
    async fn timeline_since(
        &self,
        cx: &Ctx,
        since: Option<Timestamp>,
        kinds: &[String],
        cursor: Option<&str>,
        limit: Option<u32>,
    ) -> Result<TimelinePage, CrmError>;

    /// Creates a deal for a company with no open deal in the pipeline.
    ///
    /// # Errors
    /// `Conflict { existing }` when the company has an open deal, `Invalid`, `NotFound`.
    async fn create_deal(&self, cx: &Ctx, input: CreateDeal) -> Result<Deal, CrmError>;

    /// Reads a deal by key or id.
    ///
    /// # Errors
    /// `NotFound`.
    async fn deal(&self, cx: &Ctx, key: &str) -> Result<Deal, CrmError>;

    /// Merge patch.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`, `PreconditionRequired`.
    async fn update_deal(
        &self,
        cx: &Ctx,
        key: &str,
        patch: DealPatch,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError>;

    /// Moves between open stages under the column lock.
    ///
    /// # Errors
    /// `Invalid` for a closed target or anchors in another column.
    async fn move_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError>;

    /// Closes won or lost (or changes the outcome of a closed deal); Won and Lost are always reviewed for agents.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict`.
    async fn close_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: CloseDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError>;

    /// Returns a closed deal to an open stage.
    ///
    /// # Errors
    /// `Conflict { existing }` when the company has another open deal.
    async fn reopen_deal(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReopenDeal,
        expected: Option<Version>,
    ) -> Result<Deal, CrmError>;

    /// Sets the next action as a Tasks task (ADR-0086). Agents only suggest.
    ///
    /// # Errors
    /// `Invalid`, `NotFound`, `Forbidden`, `Unavailable` when Tasks fails.
    async fn set_next_action(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetNextAction,
    ) -> Result<Deal, CrmError>;

    /// Creates a person by hand.
    ///
    /// # Errors
    /// `Invalid`, `Conflict { existing }` for an email held by another person, `Forbidden`
    /// without `dc:crm.pii` for contact details.
    async fn create_person(&self, cx: &Ctx, input: CreatePerson) -> Result<Person, CrmError>;

    /// Finds the active person for an email (same normalisation and erasure rules as
    /// `resolve_person`; a merged person answers with the survivor) or creates one with origin
    /// `campaign`. Without an email it always creates, unless `request_key` was already used.
    /// Emits `crm.person.created` once; never creates a company.
    ///
    /// # Errors
    /// `Invalid` (an erased address, code `erased`), `Forbidden` without `dc:crm.pii` for contact
    /// details, `Disabled`.
    async fn ensure_person(&self, cx: &Ctx, input: EnsurePerson)
    -> Result<EnsuredPerson, CrmError>;

    /// Reads a person by key or id; contact details are masked without `dc:crm.pii`.
    ///
    /// # Errors
    /// `NotFound`.
    async fn person(&self, cx: &Ctx, key: &str) -> Result<Person, CrmError>;

    /// Merge patch; `emails` is a full replacement list.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Conflict { existing }`, `VersionConflict`.
    async fn update_person(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PersonPatch,
        expected: Option<Version>,
    ) -> Result<Person, CrmError>;

    /// `GET /crm/resolve`: by domain, or by email with `dc:crm.pii`.
    ///
    /// # Errors
    /// `Forbidden` for an email without the class, `Invalid` when neither is given.
    async fn resolve(
        &self,
        cx: &Ctx,
        email: Option<&str>,
        domain: Option<&str>,
    ) -> Result<Resolution, CrmError>;

    /// C4: the company for a domain or an email (domain rules, overrides, exact domain).
    ///
    /// # Errors
    /// `Disabled` while the module is off.
    async fn resolve_company(
        &self,
        cx: &Ctx,
        domain_or_email: &str,
    ) -> Result<CompanyResolution, CrmError>;

    /// C4: the person for an email, optionally creating one when the company is known. An erased
    /// person is never recreated.
    ///
    /// # Errors
    /// `Disabled` while the module is off.
    async fn resolve_person(
        &self,
        cx: &Ctx,
        email: &str,
        display_name: Option<&str>,
        create: CreatePolicy,
    ) -> Result<PersonResolution, CrmError>;

    /// C6: matches a meeting's participants; unknown business domains open suggestions.
    ///
    /// # Errors
    /// `Disabled` while the module is off.
    async fn match_participants(
        &self,
        cx: &Ctx,
        request: MatchRequest,
    ) -> Result<Matches, CrmError>;

    /// [`resolve`](Self::resolve) inside one project. `None` is the caller's only project (the
    /// Default project while isolation is off); a `Some` the implementation does not support is
    /// `Unavailable`, so a caller never silently reads another project's rows.
    ///
    /// # Errors
    /// As `resolve`.
    async fn resolve_in(
        &self,
        cx: &Ctx,
        email: Option<&str>,
        domain: Option<&str>,
        project: Option<uuid::Uuid>,
    ) -> Result<Resolution, CrmError> {
        match project {
            None => self.resolve(cx, email, domain).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }

    /// [`resolve_company`](Self::resolve_company) inside one project (see [`resolve_in`](Self::resolve_in)).
    ///
    /// # Errors
    /// As `resolve_company`.
    async fn resolve_company_in(
        &self,
        cx: &Ctx,
        domain_or_email: &str,
        project: Option<uuid::Uuid>,
    ) -> Result<CompanyResolution, CrmError> {
        match project {
            None => self.resolve_company(cx, domain_or_email).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }

    /// [`resolve_person`](Self::resolve_person) inside one project (see [`resolve_in`](Self::resolve_in)).
    ///
    /// # Errors
    /// As `resolve_person`.
    async fn resolve_person_in(
        &self,
        cx: &Ctx,
        email: &str,
        display_name: Option<&str>,
        create: CreatePolicy,
        project: Option<uuid::Uuid>,
    ) -> Result<PersonResolution, CrmError> {
        match project {
            None => self.resolve_person(cx, email, display_name, create).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }

    /// [`ensure_person`](Self::ensure_person) inside one project (see [`resolve_in`](Self::resolve_in)).
    ///
    /// # Errors
    /// As `ensure_person`.
    async fn ensure_person_in(
        &self,
        cx: &Ctx,
        input: EnsurePerson,
        project: Option<uuid::Uuid>,
    ) -> Result<EnsuredPerson, CrmError> {
        match project {
            None => self.ensure_person(cx, input).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }

    /// [`match_participants`](Self::match_participants) inside one project (see [`resolve_in`](Self::resolve_in)).
    ///
    /// # Errors
    /// As `match_participants`.
    async fn match_participants_in(
        &self,
        cx: &Ctx,
        request: MatchRequest,
        project: Option<uuid::Uuid>,
    ) -> Result<Matches, CrmError> {
        match project {
            None => self.match_participants(cx, request).await,
            Some(_) => Err(CrmError::Unavailable),
        }
    }

    /// Open company suggestions.
    ///
    /// # Errors
    /// `Disabled` or `Unavailable`.
    async fn suggestions(&self, cx: &Ctx) -> Result<Vec<Suggestion>, CrmError>;

    /// Creates the company (and optionally an Inbound deal) for a suggested domain and resolves the Inbox item.
    ///
    /// # Errors
    /// `NotFound`, `Conflict { existing }`.
    async fn add_suggestion(
        &self,
        cx: &Ctx,
        domain: &str,
        input: AddSuggestion,
    ) -> Result<Company, CrmError>;

    /// Ignores a suggested domain for good and resolves the Inbox item.
    ///
    /// # Errors
    /// `NotFound`.
    async fn ignore_suggestion(&self, cx: &Ctx, domain: &str) -> Result<(), CrmError>;

    /// Makes a matching decision by hand; never reverted automatically. Not for agents.
    ///
    /// # Errors
    /// `Forbidden`, `Invalid`.
    async fn set_override(
        &self,
        cx: &Ctx,
        input: SetMatchOverride,
    ) -> Result<MatchOverride, CrmError>;

    /// Removes an override.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`.
    async fn remove_override(&self, cx: &Ctx, id: uuid::Uuid) -> Result<(), CrmError>;

    /// CSV (RFC 4180, formula-escaped) of the readable rows; PII masked without the class; refused for agents.
    ///
    /// # Errors
    /// `Forbidden` for agents.
    async fn export(&self, cx: &Ctx, entity: ExportEntity) -> Result<String, CrmError>;

    /// The signal rules and their settings (CC5 D6).
    ///
    /// # Errors
    /// `Forbidden` unless the caller is a CRM administrator.
    async fn signal_rules(&self, cx: &Ctx) -> Result<Vec<SignalRule>, CrmError>;

    /// Changes a rule's switch, parameters or cooldown; audited, administrators only, never agents.
    ///
    /// # Errors
    /// `Forbidden`, `Invalid` (pointer under `/params`), `VersionConflict`.
    async fn update_signal_rule(
        &self,
        cx: &Ctx,
        key: SignalRuleKey,
        patch: PatchSignalRule,
        expected: Option<Version>,
    ) -> Result<SignalRule, CrmError>;

    /// Signals across the companies the viewer may read, newest first (CC5 D8).
    ///
    /// # Errors
    /// `Invalid` for a bad company key, cursor or limit.
    async fn signals(&self, cx: &Ctx, query: SignalQuery) -> Result<SignalPage, CrmError>;

    /// How many signals the viewer may read in `state`.
    ///
    /// # Errors
    /// `Disabled` or `Unavailable`.
    async fn signal_count(
        &self,
        cx: &Ctx,
        state: SignalState,
        owner: Option<String>,
    ) -> Result<u64, CrmError>;

    /// Acknowledges a signal once; a second call returns the stored acknowledgement.
    ///
    /// # Errors
    /// `NotFound` for an unknown or unreadable signal, `Forbidden`.
    async fn acknowledge_signal(&self, cx: &Ctx, id: uuid::Uuid) -> Result<Signal, CrmError>;

    /// Sets the next action of the company's open deal, then acknowledges the signal (D9).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `NoOpenDeal`, `Invalid`.
    async fn follow_up_signal(
        &self,
        cx: &Ctx,
        id: uuid::Uuid,
        input: FollowUpSignal,
    ) -> Result<Signal, CrmError>;

    /// The Revenue panel of a company (D11).
    ///
    /// # Errors
    /// `NotFound` for an unknown or unreadable company.
    async fn company_revenue(&self, cx: &Ctx, key: &str) -> Result<CompanyRevenue, CrmError>;

    /// The product accounts linked to a company, and those unlinked by hand (D10).
    ///
    /// # Errors
    /// `NotFound` for an unknown or unreadable company.
    async fn company_accounts(&self, cx: &Ctx, key: &str) -> Result<Vec<AccountLink>, CrmError>;

    /// Links a product account to a company by hand (an override that moves the account when it
    /// was linked to another company). Idempotent.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` for a reference that is not `namespace:id`.
    async fn link_account(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkAccount,
    ) -> Result<AccountLink, CrmError>;

    /// Unlinks a product account from a company by hand; automatic linking never restores it.
    /// Idempotent.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid` for a reference that is not `namespace:id`.
    async fn unlink_account(&self, cx: &Ctx, key: &str, account_ref: &str) -> Result<(), CrmError>;
}
