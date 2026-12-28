//! Meetings' participant matching over the Directory (DR4 task 3, ADR-0126 section 11).
//!
//! While the CRM cannot answer (its plugin is off or its kill switch is), Meetings links the
//! external participants of a meeting to the people and organizations the Directory already knows.
//! [`DirectoryParticipants`] does what `crm.match_participants` does for the READS of a match and
//! nothing else:
//!
//! - the same rules: a meeting's override first (`M-n` to an organization or to nobody), then per
//!   address the workspace domains, the domain rules (internal, ignored, free-mail, disposable),
//!   the overrides (an address beats a domain), the organization that holds the domain, and the
//!   person by exact address and by normalised key, through the Directory's resolver (the same
//!   answers as the CRM's for the same input and caller, proved by the replay);
//! - the same project (`crm_project`), and the same module-level check the CRM makes
//!   (`module_access(cx, Write)`, a refusal is `Forbidden`);
//! - the same choice of the primary organization: the most external participants, ties to the
//!   older organization. The CRM breaks a tie in favour of an open deal first; a deal is a CRM
//!   facet the Directory does not hold, so that step is absent here.
//!
//! Since release R2 (DR5b) it also creates the person of a participant at a known organization,
//! under the CRM's rules (`IfOrgKnown`, method "meeting", Meetings' own delegated writer): the
//! record is unadopted until the CRM is back and adopts it. Not done, because they are CRM facets
//! (the CRM does them when it is back, as the meeting stays eligible for its re-match): no
//! decision is recorded, no suggestion is raised for an unknown business domain, and an
//! organization carries no relationship (so no category).
//!
//! [`DirectoryParticipants::gated`] is the production adapter: `serves` asks the shared gate
//! ([`DirectoryGate::serves`]), so an installation whose back-fill has not finished behaves as
//! before. [`DirectoryParticipants::forced`] is the replay seam's, which skips the gate.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_authz::{Action, Resource, Visibility, require};
use wrapt_core::Ctx;
use wrapt_crm_api::{COMPANY, EntityRef, MatchRequest, MatchedCompany, Matches, PERSON};
use wrapt_directory_api::{
    AssertionMethod, CreationPolicy, DirectoryError, DirectoryResolver, EnsurePerson,
    MeetingOverride, OrganizationLink, ResolveRule, ResolvedRef, SourceArrival,
};
use wrapt_identifiers::{normalize_domain, normalize_email};
use wrapt_meetings::{DirectoryLinkError, DirectoryLinks, GuestMeeting, ParticipantDirectory};

use crate::Platform;
use crate::modules::directory::creation::Creator;
use crate::modules::directory::resolve::{crm_project_in, resolver};
use crate::modules::directory::sources::{MEETING_GUESTS, guest_request};
use crate::modules::directory::{DirectoryGate, gate};

/// Meetings' `ParticipantDirectory` over the Directory's resolver.
pub struct DirectoryParticipants {
    projects: wrapt_projects::Projects,
    reads: Arc<dyn DirectoryResolver>,
    /// The shared gate; `None` forces the Directory path (the replay seam).
    gate: Option<DirectoryGate>,
    /// Meetings' own delegated writer, for creating and asserting people.
    creator: Creator,
}

impl DirectoryParticipants {
    /// The production adapter: serves only while the gate says so.
    #[must_use]
    pub fn gated(p: &Platform) -> Self {
        Self {
            projects: p.projects.clone(),
            reads: resolver(p),
            gate: Some(gate(p)),
            creator: Creator::new(p, "meetings", wrapt_meetings::SCHEMA),
        }
    }

    /// The adapter with the path forced: it serves whatever the gate says (the replay seam).
    #[must_use]
    pub fn forced(p: &Platform) -> Self {
        Self {
            projects: p.projects.clone(),
            reads: resolver(p),
            gate: None,
            creator: Creator::new(p, "meetings", wrapt_meetings::SCHEMA),
        }
    }

    /// The CRM's `module_access(cx, Write)`: `Err` is its `Forbidden`.
    fn module_write(cx: &Ctx) -> Result<(), DirectoryLinkError> {
        require(
            cx.principal(),
            Action::Write,
            &Resource {
                id: Uuid::nil(),
                module: wrapt_crm_api::MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|_| DirectoryLinkError::Forbidden)
    }

    fn failure(error: &DirectoryError) -> DirectoryLinkError {
        tracing::warn!(error = %error, "meetings: the Directory call failed");
        DirectoryLinkError::Unavailable
    }

    /// The person and organization one address resolves to, creating nothing: the CRM's
    /// `resolve_person(.., Never)`, as the replay compares it.
    ///
    /// # Errors
    /// [`DirectoryLinkError`].
    pub async fn address(
        &self,
        cx: &Ctx,
        email: &str,
    ) -> Result<wrapt_directory_api::PersonResolution, DirectoryLinkError> {
        Self::module_write(cx)?;
        let project = self.project(cx).await?;
        self.reads
            .resolve_person(cx, project, email)
            .await
            .map_err(|e| Self::failure(&e))
    }

    async fn project(&self, cx: &Ctx) -> Result<Uuid, DirectoryLinkError> {
        crm_project_in(&self.projects, cx).await.map_err(|e| {
            tracing::warn!(error = %e, "meetings: the project of a match is unavailable");
            DirectoryLinkError::Unavailable
        })
    }
}

fn organization_ref(found: &ResolvedRef) -> EntityRef {
    EntityRef {
        key: format!("{COMPANY}-{}", found.number),
        name: found.name.clone(),
    }
}

fn person_ref(found: &ResolvedRef) -> EntityRef {
    EntityRef {
        key: format!("{PERSON}-{}", found.number),
        name: found.name.clone(),
    }
}

fn empty() -> DirectoryLinks {
    DirectoryLinks {
        matches: Matches {
            persons: Vec::new(),
            companies: Vec::new(),
            primary_company: None,
            suggestions: Vec::new(),
        },
        persons: HashMap::new(),
    }
}

#[async_trait]
impl ParticipantDirectory for DirectoryParticipants {
    async fn serves(&self, cx: &Ctx) -> bool {
        match &self.gate {
            Some(gate) => gate.serves(cx).await,
            None => true,
        }
    }

    async fn assert_matched(&self, cx: &Ctx, emails: &[String]) -> Result<(), DirectoryLinkError> {
        Self::module_write(cx)?;
        let project = self.project(cx).await?;
        for email in emails {
            let done = self
                .creator
                .ensure(
                    cx,
                    &EnsurePerson {
                        project,
                        email: email.clone(),
                        display_name: None,
                        policy: CreationPolicy::Never,
                        method: AssertionMethod::Meeting,
                        organization: OrganizationLink::ByDomain,
                    },
                )
                .await;
            match done {
                Ok(_) | Err(DirectoryError::Invalid(_)) => {}
                Err(e) => return Err(Self::failure(&e)),
            }
        }
        Ok(())
    }

    async fn create_guests(
        &self,
        cx: &Ctx,
        meeting: &GuestMeeting,
    ) -> Result<(), DirectoryLinkError> {
        Self::module_write(cx)?;
        let failed = |e: DirectoryError| Self::failure(&e);
        let since = self
            .creator
            .source_on_since(cx, MEETING_GUESTS)
            .await
            .map_err(failed)?;
        if since.is_none_or(|since| meeting.start < since) {
            return Ok(());
        }
        if !self.serves(cx).await {
            return Err(DirectoryLinkError::Unavailable);
        }
        // The rules of a match are the CRM's project's, as for the match itself.
        let rules = self.project(cx).await?;
        if self
            .reads
            .meeting_override(cx, rules, &meeting.meeting_ref)
            .await
            .map_err(failed)?
            == MeetingOverride::NoCompany
        {
            return Ok(());
        }
        let project = self
            .creator
            .source_project(cx, meeting.project)
            .await
            .map_err(failed)?;
        for guest in &meeting.guests {
            let arrival = SourceArrival::At(meeting.start);
            let request = guest_request(guest, &meeting.meeting_ref, project, arrival);
            match self.creator.ensure(cx, &request).await {
                // An address that is none is no guest.
                Ok(_) | Err(DirectoryError::Invalid(_)) => {}
                Err(e) => return Err(failed(e)),
            }
        }
        Ok(())
    }

    async fn end_unkept_guests(&self, cx: &Ctx) -> Result<u64, DirectoryLinkError> {
        self.creator
            .end_unkept(cx, |addresses| {
                Box::pin(async move {
                    let kept = wrapt_meetings::kept_guests(self.creator.db(), cx, &addresses)
                        .await
                        .map_err(|_| DirectoryError::Unavailable)?;
                    // The Directory keeps an address with its host in ASCII.
                    Ok(kept
                        .iter()
                        .filter_map(|e| normalize_email(e).ok())
                        .map(|n| n.email)
                        .collect())
                })
            })
            .await
            .map_err(|e| Self::failure(&e))
    }

    async fn link(
        &self,
        cx: &Ctx,
        request: MatchRequest,
    ) -> Result<DirectoryLinks, DirectoryLinkError> {
        Self::module_write(cx)?;
        let project = self.project(cx).await?;
        if request.flags.private || request.flags.recruiting {
            return Ok(empty());
        }
        let forced = match self
            .reads
            .meeting_override(cx, project, &request.meeting_ref)
            .await
            .map_err(|e| Self::failure(&e))?
        {
            MeetingOverride::NoCompany => return Ok(empty()),
            MeetingOverride::Company(found) => Some(found),
            MeetingOverride::None => None,
        };
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut persons: Vec<ResolvedRef> = Vec::new();
        let mut counts: Vec<(ResolvedRef, u32)> = Vec::new();
        for participant in &request.participants {
            let Ok(n) = normalize_email(&participant.email) else {
                continue;
            };
            if !seen.insert(n.email.clone()) {
                continue;
            }
            if normalize_domain(&n.domain).is_err() {
                continue;
            }
            let (organization, rule) = match &forced {
                Some(found) => (Some(found.clone()), ResolveRule::Override),
                None => {
                    let r = self
                        .reads
                        .resolve_organization(cx, project, &n.email)
                        .await
                        .map_err(|e| Self::failure(&e))?;
                    (r.organization, r.rule)
                }
            };
            match rule {
                ResolveRule::Internal
                | ResolveRule::Ignored
                | ResolveRule::Disposable
                | ResolveRule::NoMatch => continue,
                ResolveRule::Override if organization.is_none() => continue,
                _ => {}
            }
            let mut who = self
                .reads
                .resolve_person(cx, project, &n.email)
                .await
                .map_err(|e| Self::failure(&e))?;
            if who.rule == ResolveRule::Erased {
                continue;
            }
            // The CRM's `person_core`: a person is created only where the organization is known
            // (the meeting's override counts); a known person is found. Either way Meetings
            // records itself as a source.
            let created = self
                .creator
                .ensure(
                    cx,
                    &EnsurePerson {
                        project,
                        email: n.email.clone(),
                        display_name: participant.display_name.clone(),
                        policy: if organization.is_some() {
                            CreationPolicy::IfOrgKnown
                        } else {
                            CreationPolicy::Never
                        },
                        method: AssertionMethod::Meeting,
                        organization: match &forced {
                            Some(found) => OrganizationLink::Forced(found.id),
                            None => OrganizationLink::ByDomain,
                        },
                    },
                )
                .await
                .map_err(|e| Self::failure(&e))?;
            // Also somebody only a creation source knew: the rule makes them an ordinary person.
            if who.person.is_none() && created.person.is_some() {
                who = self
                    .reads
                    .resolve_person(cx, project, &n.email)
                    .await
                    .map_err(|e| Self::failure(&e))?;
            }
            if let Some(person) = who.person
                && !persons.iter().any(|p| p.id == person.id)
            {
                persons.push(person);
            }
            if let Some(found) = organization {
                match counts.iter_mut().find(|(c, _)| c.id == found.id) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((found, 1)),
                }
            }
        }
        // Most external participants first; a tie goes to the older organization.
        counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.number.cmp(&b.0.number)));
        let mut links = empty();
        links.matches.primary_company = counts.first().map(|(c, _)| organization_ref(c));
        links.matches.companies = counts
            .iter()
            .map(|(c, n)| MatchedCompany {
                company: organization_ref(c),
                relationship: None,
                participants: *n,
                has_open_deal: false,
            })
            .collect();
        links.matches.persons = persons.iter().map(person_ref).collect();
        // Which participant is which person: ask about each address, as the job does of the CRM.
        if !links.matches.persons.is_empty() {
            for participant in &request.participants {
                let who = self
                    .reads
                    .resolve_person(cx, project, &participant.email)
                    .await;
                match who {
                    Ok(found) => {
                        if let Some(person) = found.person {
                            let r = person_ref(&person);
                            links
                                .persons
                                .insert(participant.email.clone(), (r.key, r.name));
                        }
                    }
                    Err(DirectoryError::Invalid(_) | DirectoryError::NotFound) => {}
                    Err(e) => return Err(Self::failure(&e)),
                }
            }
        }
        Ok(links)
    }
}
