//! Persons, their emails and their affiliations (contacts) (CC4 D4, D7). Emails, phones and
//! LinkedIn URLs need `dc:crm.pii` to write; events carry counts and flags only.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp, Version, principal::Principal};
use wrapt_crm_api::{
    AddContact, COMPANY, CompanyUpdatedV1, Contact, ContactPatch, CountChange, CreatePerson,
    CrmError, EmailInput, EnsurePerson, EnsuredPerson, FieldChange, FieldEntity, Origin, PERSON,
    Person, PersonChangesV1, PersonCreatedV1, PersonPatch, PersonRef, PersonStatus,
    PersonUpdatedV1,
};
use wrapt_db::{DbError, Tx};
use wrapt_directory_api::{ClaimRecord, EntityKind, RegisterEntity, Visibility};
use wrapt_graph::{Access, EntityMetaPatch, LinkKey, LinkSource, NewLink};

use super::{
    Failure, Service, acl_snapshot, agent_create, companies, custom, in_tx, invalid,
    is_email_conflict, next_version, provenance, require_row, unavailable, view,
};
use crate::directory::mirror;
use crate::{
    matching::{erased, normalize::normalize_email},
    pii,
    repo::{self, CompanyRow, PersonRow, Which},
};

/// An email after normalisation, with its primary flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Email {
    email: String,
    match_key: String,
    primary: bool,
}

fn require_pii(cx: &Ctx) -> Result<(), CrmError> {
    if pii::can_see(cx.principal()) {
        Ok(())
    } else {
        Err(CrmError::Forbidden)
    }
}

fn emails_of(inputs: &[EmailInput]) -> Result<Vec<Email>, CrmError> {
    if inputs.len() > 20 {
        return Err(invalid("/emails", "A person has at most 20 emails."));
    }
    let mut out: Vec<Email> = Vec::with_capacity(inputs.len());
    for (i, input) in inputs.iter().enumerate() {
        let n = normalize_email(&input.email).map_err(|_| {
            invalid(
                &format!("/emails/{i}/email"),
                "The value must be an email address such as name@example.com.",
            )
        })?;
        if out.iter().any(|e| e.email == n.email) {
            return Err(invalid(
                &format!("/emails/{i}/email"),
                "The email is listed twice.",
            ));
        }
        out.push(Email {
            email: n.email,
            match_key: n.match_key,
            primary: input.primary,
        });
    }
    match out.iter().filter(|e| e.primary).count() {
        0 => {
            if let Some(first) = out.first_mut() {
                first.primary = true;
            }
        }
        1 => {}
        _ => return Err(invalid("/emails", "At most one email is primary.")),
    }
    Ok(out)
}

fn clean_name(name: &str) -> Result<String, CrmError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > 200 {
        return Err(invalid(
            "/full_name",
            "The name must contain 1 to 200 characters.",
        ));
    }
    Ok(name.to_owned())
}

fn clean_phone(phone: &str) -> Result<String, CrmError> {
    let phone = phone.trim();
    let ok = !phone.is_empty()
        && phone.chars().count() <= 40
        && phone.chars().any(|c| c.is_ascii_digit())
        && phone
            .chars()
            .all(|c| c.is_ascii_digit() || " +()-.".contains(c));
    if ok {
        Ok(phone.to_owned())
    } else {
        Err(invalid(
            "/phone",
            "The phone must contain digits and at most 40 characters.",
        ))
    }
}

fn clean_linkedin(url: &str) -> Result<String, CrmError> {
    let url = url.trim();
    let ok = url.len() <= 300
        && (url.starts_with("https://") || url.starts_with("http://"))
        && !url.contains(char::is_whitespace);
    if ok {
        Ok(url.to_owned())
    } else {
        Err(invalid(
            "/linkedin_url",
            "The LinkedIn URL must be an http(s) URL.",
        ))
    }
}

/// The person who holds one of `emails` (other than `except`): the key when readable.
async fn email_holder(
    tx: &mut Tx,
    p: &Principal,
    project: Option<Uuid>,
    emails: &[String],
    except: Option<Uuid>,
) -> Result<Option<Option<String>>, Failure> {
    let mut q = sqlx::QueryBuilder::new("SELECT pe.number, (");
    repo::visible(&mut q, p, "pe")?;
    q.push(") AS readable FROM crm.person_email e JOIN crm.person pe ON pe.id = e.person_id WHERE e.email = ANY(")
        .push_bind(emails.to_vec())
        .push(")");
    if let Some(project) = project {
        q.push(" AND ");
        repo::push_in_project(&mut q, "pe.project_id", project);
    }
    if let Some(except) = except {
        q.push(" AND e.person_id <> ").push_bind(except);
    }
    q.push(" ORDER BY pe.number LIMIT 1");
    let Some(row) = q.build().fetch_optional(&mut **tx).await? else {
        return Ok(None);
    };
    let number: i64 = row.try_get("number")?;
    let readable: bool = row.try_get("readable")?;
    Ok(Some(readable.then(|| format!("{PERSON}-{number}"))))
}

/// Refuses an address whose normalised key belongs to an erased person (ADR-0019, CC4 D17). The
/// message names no address and no person.
async fn refuse_erased(tx: &mut Tx, emails: &[Email]) -> Result<(), Failure> {
    for (i, e) in emails.iter().enumerate() {
        if erased::is_erased(tx, &e.match_key).await? {
            return Err(invalid(
                &format!("/emails/{i}/email"),
                "This address belongs to an erased person and cannot be used again.",
            )
            .into());
        }
    }
    Ok(())
}

async fn insert_emails(
    tx: &mut Tx,
    person: Uuid,
    project: Option<Uuid>,
    emails: &[Email],
    at: Timestamp,
) -> Result<(), Failure> {
    for e in emails {
        sqlx::query(
            "INSERT INTO crm.person_email (email, match_key, person_id, is_primary, source, created_at, project_id) \
             VALUES ($1,$2,$3,$4,'manual',$5,$6)",
        )
        .bind(&e.email)
        .bind(&e.match_key)
        .bind(person)
        .bind(e.primary)
        .bind(at)
        .bind(project)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// The current contacts of a company as person keys, primary first.
pub(crate) async fn contact_keys(tx: &mut Tx, company: Uuid) -> Result<Vec<String>, Failure> {
    let numbers: Vec<i64> = sqlx::query_scalar(
        "SELECT pe.number FROM crm.affiliation a JOIN crm.person pe ON pe.id = a.person_id \
         WHERE a.company_id = $1 AND a.is_current AND pe.deleted_at IS NULL \
         ORDER BY a.is_primary_contact DESC, pe.number",
    )
    .bind(company)
    .fetch_all(&mut **tx)
    .await?;
    Ok(numbers
        .into_iter()
        .map(|n| format!("{PERSON}-{n}"))
        .collect())
}

/// A checked person patch: the cleaned name, emails, phone and LinkedIn URL, and the values the
/// email-race check reads.
pub(crate) type PersonPrep = (
    Option<String>,
    Option<Vec<Email>>,
    Option<Option<String>>,
    Option<Option<String>>,
    Prepared,
);

/// A checked contact: the company, the cleaned title, the prepared new person and the existing
/// person's key.
pub(crate) type ContactPrep = (Which, Option<String>, Option<Prepared>, Option<Which>);

/// What adding a contact did.
pub(crate) struct AddedContact {
    pub(crate) contact: Contact,
    pub(crate) company_id: Uuid,
    pub(crate) person_id: Uuid,
    pub(crate) person_key: String,
    /// The person was created by this call.
    pub(crate) created: bool,
}

impl Service {
    pub(crate) async fn get_person(&self, cx: &Ctx, key: &str) -> Result<Person, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(PERSON, key).ok_or(CrmError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let mut row = repo::read_person_any(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        // A merged key answers with the survivor and the key asked for (CC6 D9).
        let asked = (row.status == "merged").then(|| row.key());
        if asked.is_some() {
            let survivor = repo::merged_into(&mut tx, "person", row.id)
                .await?
                .ok_or(CrmError::NotFound)?;
            row = repo::read_person(&mut tx, cx.principal(), Which::Id(survivor), false).await?;
            require_row(cx, Action::Read, &row.guard())?;
        }
        let mut person = view::person(&mut tx, cx.principal(), &row).await?;
        person.redirected_from = asked;
        Ok(person)
    }

    pub(crate) async fn create_person_in(
        &self,
        cx: &Ctx,
        input: CreatePerson,
    ) -> Result<Person, Failure> {
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let prepared = Prepared::of(cx, &input)?;
        let project = self
            .for_create(input.project.as_deref())
            .project(cx, true)
            .await?;
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, {
            let prepared = prepared.clone();
            move |tx| {
                let (s, cx, input, prepared) =
                    (s.clone(), caller.clone(), input.clone(), prepared.clone());
                Box::pin(async move {
                    let row = s
                        .create_person_tx(tx, &cx, &input, &prepared, None, project)
                        .await?;
                    view::person(tx, cx.principal(), &row).await
                })
            }
        })
        .await;
        self.email_race(cx, Some(project), &prepared, outcome).await
    }

    /// `ensure_person`: the active person for an email or request key, or a new one with origin
    /// `campaign` (CM4 A1). An erased address is refused; a company is never created.
    pub(crate) async fn ensure_person_in(
        &self,
        cx: &Ctx,
        input: EnsurePerson,
    ) -> Result<EnsuredPerson, Failure> {
        self.enabled(cx)?;
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let name = clean_name(&input.full_name)?;
        if input.email.is_some() || input.linkedin_url.is_some() {
            require_pii(cx)?;
        }
        let normalised = input
            .email
            .as_deref()
            .map(|e| {
                normalize_email(e)
                    .map_err(|_| invalid("/email", "The value must be an email address."))
            })
            .transpose()?;
        let linkedin = input
            .linkedin_url
            .as_deref()
            .map(clean_linkedin)
            .transpose()?;
        let key = match input.request_key.as_deref().map(str::trim) {
            Some(k) if k.is_empty() || k.chars().count() > 200 => {
                return Err(
                    invalid("/request_key", "The key must contain 1 to 200 characters.").into(),
                );
            }
            other => other.map(str::to_owned),
        };
        let prepared = Prepared {
            name,
            emails: normalised
                .iter()
                .map(|n| Email {
                    email: n.email.clone(),
                    match_key: n.match_key.clone(),
                    primary: true,
                })
                .collect(),
            phone: None,
            linkedin,
        };
        let create = CreatePerson {
            full_name: prepared.name.clone(),
            ..CreatePerson::default()
        };
        let project = self.project(cx, true).await?;
        let mut last = None;
        // A concurrent twin takes the key or the address between the check and the insert; the
        // second pass then finds it.
        for _ in 0..2 {
            let (s, caller) = (self.clone(), cx.clone());
            let outcome = in_tx(&self.deps.db, cx, {
                let (prepared, create, key, normalised) = (
                    prepared.clone(),
                    create.clone(),
                    key.clone(),
                    normalised.clone(),
                );
                move |tx| {
                    let (s, cx) = (s.clone(), caller.clone());
                    let (prepared, create, key, normalised) = (
                        prepared.clone(),
                        create.clone(),
                        key.clone(),
                        normalised.clone(),
                    );
                    Box::pin(async move {
                        s.ensure_person_tx(
                            tx,
                            &cx,
                            project,
                            &prepared,
                            &create,
                            key,
                            normalised.as_ref(),
                        )
                        .await
                    })
                }
            })
            .await;
            let retry = matches!(
                &outcome,
                Err(Failure::Db(DbError::Conflict { constraint: Some(name), .. }))
                    if name == "person_ensure_key_idx" || is_email_conflict(name)
            );
            if !retry {
                return outcome;
            }
            last = Some(outcome);
        }
        last.unwrap_or_else(|| Err(CrmError::Unavailable.into()))
    }

    #[allow(clippy::too_many_arguments)]
    async fn ensure_person_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        prepared: &Prepared,
        create: &CreatePerson,
        key: Option<String>,
        email: Option<&crate::matching::normalize::NormalizedEmail>,
    ) -> Result<EnsuredPerson, Failure> {
        let mut found = None;
        if let Some(key) = &key {
            let mut q = sqlx::QueryBuilder::new("SELECT id FROM crm.person WHERE ensure_key = ");
            q.push_bind(key.clone()).push(" AND ");
            repo::push_in_project(&mut q, "project_id", project);
            found = q
                .build_query_scalar::<Uuid>()
                .fetch_optional(&mut **tx)
                .await?;
        }
        if found.is_none()
            && let Some(n) = email
        {
            if erased::is_erased(tx, &n.match_key).await? {
                return Err(CrmError::Invalid(vec![wrapt_core::FieldError::new(
                    "/email",
                    "erased",
                    "This address belongs to an erased person and cannot be used again.",
                )])
                .into());
            }
            let hit = self.person_for(tx, cx, project, n).await?;
            if let Some(hit) = &hit
                && hit.unadopted
                && hit.readable
            {
                // The address belongs to a record the CRM has not adopted: adopt it, as the
                // matching intake does (ADR-0126 section 15, DR5a).
                self.adopt_directory_person(tx, cx, hit.id, companies::origin_of(cx, None), false)
                    .await?;
            }
            found = hit.map(|hit| hit.id);
        }
        if let Some(mut id) = found {
            // A merged person answers with the survivor.
            for _ in 0..8 {
                match repo::merged_into(tx, "person", id).await? {
                    Some(next) => id = next,
                    None => break,
                }
            }
            let row = repo::read_person(tx, cx.principal(), Which::Id(id), false).await?;
            // A request key or an address that leads to an erased person never returns it.
            if row.status == "erased" {
                return Err(CrmError::Invalid(vec![wrapt_core::FieldError::new(
                    "/request_key",
                    "erased",
                    "This person was erased and cannot be used again.",
                )])
                .into());
            }
            let person = view::person(tx, cx.principal(), &row).await?;
            return Ok(EnsuredPerson {
                person,
                created: false,
            });
        }
        let row = self
            .create_person_tx(tx, cx, create, prepared, None, project)
            .await?;
        if let Some(key) = &key {
            sqlx::query("UPDATE crm.person SET ensure_key = $1 WHERE id = $2")
                .bind(key)
                .bind(row.id)
                .execute(&mut **tx)
                .await?;
        }
        let person = view::person(tx, cx.principal(), &row).await?;
        Ok(EnsuredPerson {
            person,
            created: true,
        })
    }

    /// A concurrent writer took an email between the check and the insert.
    pub(crate) async fn email_race<T>(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
        prepared: &Prepared,
        outcome: Result<T, Failure>,
    ) -> Result<T, Failure> {
        match outcome {
            Err(Failure::Db(DbError::Conflict {
                constraint: Some(ref name),
                ..
            })) if is_email_conflict(name) => {
                let mut tx = self.begin(cx).await?;
                let list: Vec<String> = prepared.emails.iter().map(|e| e.email.clone()).collect();
                let existing = email_holder(&mut tx, cx.principal(), project, &list, None)
                    .await?
                    .flatten();
                Err(CrmError::Conflict { existing }.into())
            }
            other => other,
        }
    }

    /// Creates the person in the caller's transaction. `company` names the company the person is
    /// created for, which only the event records.
    pub(crate) async fn create_person_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreatePerson,
        prepared: &Prepared,
        company: Option<String>,
        project: Uuid,
    ) -> Result<PersonRow, Failure> {
        self.writable(cx, Some(project)).await?;
        let list: Vec<String> = prepared.emails.iter().map(|e| e.email.clone()).collect();
        // A person that only a creation source made becomes this one: it keeps its key.
        let claimed = if list.is_empty() {
            None
        } else {
            self.dir()
                .claim_source_made(
                    tx,
                    &ClaimRecord {
                        project,
                        kind: EntityKind::Person,
                        title: prepared.name.clone(),
                        values: list.clone(),
                        match_keys: prepared
                            .emails
                            .iter()
                            .map(|e| e.match_key.clone())
                            .collect(),
                    },
                )
                .await?
        };
        if let Some(existing) = email_holder(tx, cx.principal(), Some(project), &list, None).await?
        {
            return Err(CrmError::Conflict { existing }.into());
        }
        refuse_erased(tx, &prepared.emails).await?;
        let custom = custom::validate_new(tx, FieldEntity::Person, project, &input.custom).await?;
        let id = claimed.map_or_else(Uuid::now_v7, |c| c.id);
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let origin = companies::origin_of(cx, input.origin);
        let mut row = PersonRow {
            id,
            number: claimed.map_or(0, |c| c.number),
            version: Version::INITIAL,
            visibility: "org".into(),
            acl_principals: Vec::new(),
            data_class: None,
            created_at: cx.now(),
            updated_at: cx.now(),
            created_by: cx.actor().user_id().as_uuid(),
            updated_by: cx.actor().user_id().as_uuid(),
            created_via: actor.clone(),
            updated_via: actor,
            full_name: Some(prepared.name.clone()),
            phone: prepared.phone.clone(),
            linkedin_url: prepared.linkedin.clone(),
            title: None,
            status: PersonStatus::Active.as_str().into(),
            origin: origin.as_str().into(),
            custom: Value::Object(custom),
            last_seen_at: cx.now(),
            last_meeting_at: None,
            project_id: Some(project),
        };
        // The Directory owns the `P` prefix (DR5b): it draws the number and writes the graph row
        // with module `directory`, in this transaction.
        if claimed.is_none() {
            let key = self
                .dir()
                .register_entity(
                    tx,
                    &RegisterEntity {
                        id,
                        kind: EntityKind::Person,
                        title: prepared.name.clone(),
                        chip_state: Some(row.status.clone()),
                        project_id: Some(project),
                        visibility: Visibility::Org,
                        acl_principals: Vec::new(),
                        data_class: None,
                    },
                )
                .await?
                .key;
            row.number = i64::try_from(key.number()).map_err(unavailable)?;
        }
        repo::insert_person(tx, &row).await?;
        insert_emails(tx, id, Some(project), &prepared.emails, cx.now()).await?;
        mirror::mirror_person(tx, self.dir(), id).await?;
        let mut keys: Vec<String> = vec!["full_name".into()];
        for (present, key) in [
            (!prepared.emails.is_empty(), "emails"),
            (row.phone.is_some(), "phone"),
            (row.linkedin_url.is_some(), "linkedin_url"),
        ] {
            if present {
                keys.push(key.into());
            }
        }
        keys.extend(
            row.custom
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| format!("custom.{k}")),
        );
        provenance::record(
            tx,
            cx,
            id,
            keys.iter().map(String::as_str),
            &self.source(cx),
        )
        .await?;
        self.emit(
            tx,
            "crm.person.created",
            &row.key(),
            id,
            row.version,
            &PersonCreatedV1 {
                number: row.number,
                status: PersonStatus::Active,
                origin,
                email_count: u32::try_from(prepared.emails.len()).map_err(unavailable)?,
                company,
            },
            acl_snapshot(&row.guard())?,
            serde_json::Map::new(),
        )
        .await?;
        Ok(row)
    }

    /// Checks a person patch before any row is touched: PII fields need the class.
    pub(crate) fn prep_person_patch(
        &self,
        cx: &Ctx,
        patch: &PersonPatch,
    ) -> Result<PersonPrep, Failure> {
        let name = patch.full_name.as_deref().map(clean_name).transpose()?;
        let emails = match &patch.emails {
            Some(list) => {
                require_pii(cx)?;
                Some(emails_of(list)?)
            }
            None => None,
        };
        let phone = match &patch.phone {
            Some(Some(p)) => {
                require_pii(cx)?;
                Some(Some(clean_phone(p)?))
            }
            Some(None) => {
                require_pii(cx)?;
                Some(None)
            }
            None => None,
        };
        let linkedin = match &patch.linkedin_url {
            Some(Some(u)) => {
                require_pii(cx)?;
                Some(Some(clean_linkedin(u)?))
            }
            Some(None) => {
                require_pii(cx)?;
                Some(None)
            }
            None => None,
        };
        let prepared = Prepared {
            name: name.clone().unwrap_or_default(),
            emails: emails.clone().unwrap_or_default(),
            phone: None,
            linkedin: None,
        };
        Ok((name, emails, phone, linkedin, prepared))
    }

    pub(crate) async fn update_person_in(
        &self,
        cx: &Ctx,
        key: &str,
        patch: PersonPatch,
        expected: Option<Version>,
    ) -> Result<Person, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(PERSON, key).ok_or(CrmError::NotFound)?;
        let (name, emails, phone, linkedin, prepared) = self.prep_person_patch(cx, &patch)?;
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, name, emails, phone, linkedin) = (
                s.clone(),
                caller.clone(),
                patch.clone(),
                name.clone(),
                emails.clone(),
                phone.clone(),
                linkedin.clone(),
            );
            Box::pin(async move {
                s.update_person_tx(
                    tx, &cx, which, &patch, name, emails, phone, linkedin, expected,
                )
                .await
            })
        })
        .await;
        let outcome = self.email_race(cx, None, &prepared, outcome).await;
        let emails: Vec<String> = prepared.emails.iter().map(|e| e.email.clone()).collect();
        self.name_source_made(cx, EntityKind::Person, which, &emails, outcome)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_person_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: &PersonPatch,
        name: Option<String>,
        emails: Option<Vec<Email>>,
        phone: Option<Option<String>>,
        linkedin: Option<Option<String>>,
        expected: Option<Version>,
    ) -> Result<Person, Failure> {
        let old = repo::read_person(tx, cx.principal(), which, true).await?;
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if old.status == "erased" {
            return Err(invalid("/status", "An erased person cannot be changed.").into());
        }
        if expected.is_some() {
            let current = view::person(tx, cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let mut r = old.clone();
        let mut changes = PersonChangesV1::default();
        let mut keys: Vec<String> = Vec::new();
        if let Some(name) = name
            && r.full_name.as_deref() != Some(name.as_str())
        {
            r.full_name = Some(name);
            changes.name_changed = true;
            keys.push("full_name".into());
        }
        if let Some(phone) = phone
            && r.phone != phone
        {
            r.phone = phone;
            changes.phone_changed = true;
            keys.push("phone".into());
        }
        if let Some(url) = linkedin
            && r.linkedin_url != url
        {
            r.linkedin_url = url;
            changes.linkedin_changed = true;
            keys.push("linkedin_url".into());
        }
        let mut custom_changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        if let Some(values) = &patch.custom {
            let (merged, c) = custom::merge(
                tx,
                FieldEntity::Person,
                repo::project_of(r.project_id),
                &r.custom,
                values,
            )
            .await?;
            r.custom = Value::Object(merged);
            custom_changes = c;
            changes.custom_keys = custom_changes
                .keys()
                .map(|k| k.trim_start_matches("custom.").to_owned())
                .collect();
        }
        if let Some(new) = emails {
            let have: Vec<(String, bool)> = sqlx::query(
                "SELECT email, is_primary FROM crm.person_email WHERE person_id = $1 ORDER BY email",
            )
            .bind(r.id)
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(|row| Ok((row.try_get("email")?, row.try_get("is_primary")?)))
            .collect::<Result<_, sqlx::Error>>()?;
            let want: BTreeSet<(String, bool)> =
                new.iter().map(|e| (e.email.clone(), e.primary)).collect();
            if want != have.iter().cloned().collect::<BTreeSet<_>>() {
                let list: Vec<String> = new.iter().map(|e| e.email.clone()).collect();
                if let Some(existing) = email_holder(
                    tx,
                    cx.principal(),
                    Some(repo::project_of(r.project_id)),
                    &list,
                    Some(r.id),
                )
                .await?
                {
                    return Err(CrmError::Conflict { existing }.into());
                }
                refuse_erased(tx, &new).await?;
                sqlx::query("DELETE FROM crm.person_email WHERE person_id = $1")
                    .bind(r.id)
                    .execute(&mut **tx)
                    .await?;
                insert_emails(tx, r.id, r.project_id, &new, cx.now()).await?;
                changes.emails = Some(CountChange {
                    from_count: u32::try_from(have.len()).map_err(unavailable)?,
                    to_count: u32::try_from(new.len()).map_err(unavailable)?,
                });
            }
        }
        let touched = changes.name_changed
            || changes.phone_changed
            || changes.linkedin_changed
            || changes.emails.is_some()
            || !custom_changes.is_empty();
        if !touched {
            return view::person(tx, cx.principal(), &old).await;
        }
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        r.last_seen_at = cx.now();
        repo::save_person(tx, &r).await?;
        mirror::mirror_person(tx, self.dir(), r.id).await?;
        if changes.name_changed
            && let Some(title) = &r.full_name
        {
            self.deps
                .graph
                .update_entity(
                    tx,
                    r.id,
                    EntityMetaPatch {
                        title: Some(title.clone()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await?;
        }
        let mut sourced: BTreeMap<String, FieldChange> = custom_changes.clone();
        if changes.emails.is_some() {
            keys.push("emails".into());
        }
        for key in &keys {
            sourced.insert(
                key.clone(),
                FieldChange {
                    from: Value::Null,
                    to: json!(true),
                },
            );
        }
        provenance::apply(tx, cx, r.id, &sourced, &self.source(cx)).await?;
        self.emit(
            tx,
            "crm.person.updated",
            &r.key(),
            r.id,
            r.version,
            &PersonUpdatedV1 { changes },
            acl_snapshot(&r.guard())?,
            serde_json::Map::new(),
        )
        .await?;
        view::person(tx, cx.principal(), &r).await
    }

    // ------------------------------------------------------------------------- contacts

    /// Checks an added contact before any row is touched.
    pub(crate) fn prep_add_contact(
        &self,
        cx: &Ctx,
        company: &str,
        input: &AddContact,
    ) -> Result<ContactPrep, Failure> {
        let which = repo::parse_key(COMPANY, company).ok_or(CrmError::NotFound)?;
        let title = input
            .title
            .as_deref()
            .map(|t| companies::clean_text("/title", t))
            .transpose()?;
        let prepared = match &input.person {
            PersonRef::New(new) => Some(Prepared::of(cx, new)?),
            PersonRef::Existing(_) => None,
        };
        let existing = match &input.person {
            PersonRef::Existing(key) => Some(
                repo::parse_key(PERSON, key)
                    .ok_or_else(|| invalid("/person", "The person must be a key such as P-1."))?,
            ),
            PersonRef::New(_) => None,
        };
        Ok((which, title, prepared, existing))
    }

    /// Adds a contact in the caller's transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn add_contact_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: &AddContact,
        title: &Option<String>,
        prepared: &Option<Prepared>,
        existing: Option<Which>,
    ) -> Result<AddedContact, Failure> {
        let mut created = false;
        let company = repo::read_company(tx, cx.principal(), which, false, true).await?;
        self.require_write(cx, &company.guard()).await?;
        let before = contact_keys(tx, company.id).await?;
        let person = match (&input.person, existing, prepared) {
            (PersonRef::New(new), _, Some(prepared)) => {
                created = true;
                self.create_person_tx(
                    tx,
                    cx,
                    new,
                    prepared,
                    Some(company.key()),
                    repo::project_of(company.project_id),
                )
                .await?
            }
            (PersonRef::Existing(_), Some(which), _) => {
                let p = repo::read_person(tx, cx.principal(), which, true)
                    .await
                    .map_err(|e| match e {
                        Failure::Error(CrmError::NotFound) => Failure::Error(invalid(
                            "/person",
                            "The person must be an existing person.",
                        )),
                        other => other,
                    })?;
                self.require_write(cx, &p.guard()).await?;
                // A contact is a person of the company's own project (ADR-0112).
                if repo::project_of(p.project_id) != repo::project_of(company.project_id) {
                    return Err(invalid("/person", "The person must be an existing person.").into());
                }
                p
            }
            _ => return Err(unavailable("person").into()),
        };
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM crm.affiliation WHERE person_id = $1 AND company_id = $2)",
        )
        .bind(person.id)
        .bind(company.id)
        .fetch_one(&mut **tx)
        .await?;
        if present {
            return Err(CrmError::Conflict { existing: None }.into());
        }
        if input.is_primary_contact {
            sqlx::query("UPDATE crm.affiliation SET is_primary_contact = false WHERE company_id = $1 AND is_primary_contact")
                .bind(company.id)
                .execute(&mut **tx)
                .await?;
        }
        sqlx::query(
            "INSERT INTO crm.affiliation (person_id, company_id, title, is_current, is_primary_contact, source, created_at) \
             VALUES ($1,$2,$3,true,$4,'manual',$5)",
        )
        .bind(person.id)
        .bind(company.id)
        .bind(title)
        .bind(input.is_primary_contact)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        self.sync_affiliation(tx, person.id, company.id, true)
            .await?;
        sqlx::query("UPDATE crm.person SET last_seen_at = $2 WHERE id = $1")
            .bind(person.id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        self.contacts_changed(tx, cx, &company, &before).await?;
        let contact = view::contact(tx, cx.principal(), company.id, person.id).await?;
        Ok(AddedContact {
            contact,
            company_id: company.id,
            person_id: person.id,
            person_key: person.key(),
            created,
        })
    }

    pub(crate) async fn add_contact_in(
        &self,
        cx: &Ctx,
        company: &str,
        input: AddContact,
    ) -> Result<Contact, Failure> {
        self.enabled(cx)?;
        agent_create(cx)?;
        let (which, title, prepared, existing) = self.prep_add_contact(cx, company, &input)?;
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, {
            let prepared = prepared.clone();
            move |tx| {
                let (s, cx, input, title, prepared) = (
                    s.clone(),
                    caller.clone(),
                    input.clone(),
                    title.clone(),
                    prepared.clone(),
                );
                Box::pin(async move {
                    let added = s
                        .add_contact_tx(tx, &cx, which, &input, &title, &prepared, existing)
                        .await?;
                    super::replay::enlisted(tx, &cx, &added.contact).await?;
                    Ok(added.contact)
                })
            }
        })
        .await;
        match &prepared {
            Some(p) => self.email_race(cx, None, p, outcome).await,
            None => outcome,
        }
    }

    pub(crate) async fn update_contact_in(
        &self,
        cx: &Ctx,
        company: &str,
        person: &str,
        patch: ContactPatch,
    ) -> Result<Contact, Failure> {
        self.enabled(cx)?;
        agent_create(cx)?;
        let which = repo::parse_key(COMPANY, company).ok_or(CrmError::NotFound)?;
        let person_which = repo::parse_key(PERSON, person).ok_or(CrmError::NotFound)?;
        let title = match &patch.title {
            Some(Some(t)) => Some(Some(companies::clean_text("/title", t)?)),
            Some(None) => Some(None),
            None => None,
        };
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, title) = (s.clone(), caller.clone(), patch.clone(), title.clone());
            Box::pin(async move {
                let company = repo::read_company(tx, cx.principal(), which, false, true).await?;
                require_row(&cx, Action::Write, &company.guard())?;
                let person = repo::read_person(tx, cx.principal(), person_which, false).await?;
                let before = contact_keys(tx, company.id).await?;
                let row = sqlx::query(
                    "SELECT title, is_current, is_primary_contact FROM crm.affiliation \
                     WHERE person_id = $1 AND company_id = $2 FOR UPDATE",
                )
                .bind(person.id)
                .bind(company.id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(CrmError::NotFound)?;
                let mut new_title: Option<String> = row.try_get("title")?;
                let mut current: bool = row.try_get("is_current")?;
                let mut primary: bool = row.try_get("is_primary_contact")?;
                if let Some(t) = title {
                    new_title = t;
                }
                if let Some(c) = patch.is_current {
                    current = c;
                }
                if let Some(p) = patch.is_primary_contact {
                    primary = p;
                }
                if primary {
                    sqlx::query("UPDATE crm.affiliation SET is_primary_contact = false WHERE company_id = $1 AND is_primary_contact AND person_id <> $2")
                        .bind(company.id)
                        .bind(person.id)
                        .execute(&mut **tx)
                        .await?;
                }
                sqlx::query(
                    "UPDATE crm.affiliation SET title = $3, is_current = $4, is_primary_contact = $5 \
                     WHERE person_id = $1 AND company_id = $2",
                )
                .bind(person.id)
                .bind(company.id)
                .bind(&new_title)
                .bind(current)
                .bind(primary)
                .execute(&mut **tx)
                .await?;
                s.sync_affiliation(tx, person.id, company.id, current).await?;
                s.contacts_changed(tx, &cx, &company, &before).await?;
                view::contact(tx, cx.principal(), company.id, person.id).await
            })
        })
        .await
    }

    pub(crate) async fn remove_contact_in(
        &self,
        cx: &Ctx,
        company: &str,
        person: &str,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        agent_create(cx)?;
        let which = repo::parse_key(COMPANY, company).ok_or(CrmError::NotFound)?;
        let person_which = repo::parse_key(PERSON, person).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move { s.remove_contact_tx(tx, &cx, which, person_which).await })
        })
        .await
    }

    /// Deletes a person this module created, by key, in a transaction of its own: the entry the
    /// compositions and tests use for the revert's last step (`delete_created_person_tx`). The
    /// person must have no affiliation left.
    pub(crate) async fn delete_created_person_in(
        &self,
        cx: &Ctx,
        person: &str,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        agent_create(cx)?;
        let which = repo::parse_key(PERSON, person).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move {
                let current = repo::read_person(tx, cx.principal(), which, true).await?;
                s.delete_created_person_tx(tx, &cx, which, current.version)
                    .await?;
                Ok(())
            })
        })
        .await
    }

    /// Soft-deletes a person this module created a moment ago (the revert of a proposed contact):
    /// only at `expected`, and only while no company still lists the person.
    pub(crate) async fn delete_created_person_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        expected: Version,
    ) -> Result<Version, Failure> {
        let old = repo::read_person(tx, cx.principal(), which, true).await?;
        self.require_write(cx, &old.guard()).await?;
        if old.version != expected {
            let current = view::person(tx, cx.principal(), &old).await?;
            Service::stale(Some(expected), old.version, old.id, &current)?;
        }
        let affiliated: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM crm.affiliation WHERE person_id = $1)")
                .bind(old.id)
                .fetch_one(&mut **tx)
                .await?;
        if affiliated {
            return Err(CrmError::Conflict { existing: None }.into());
        }
        let mut r = old.clone();
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_person(tx, &r).await?;
        sqlx::query("UPDATE crm.person SET deleted_at = $2 WHERE id = $1")
            .bind(r.id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        // Another plugin that still asserts the person in the Directory keeps it (and its graph
        // entity) active; the CRM's row is in the trash either way (ADR-0126 section 10).
        let kept = mirror::mirror_person(tx, self.dir(), r.id).await?;
        if !kept {
            self.deps.graph.delete(tx, r.id).await?;
        }
        let changes = PersonChangesV1 {
            status: Some(FieldChange {
                from: json!("active"),
                to: json!("deleted"),
            }),
            ..PersonChangesV1::default()
        };
        self.emit(
            tx,
            "crm.person.updated",
            &r.key(),
            r.id,
            r.version,
            &PersonUpdatedV1 { changes },
            acl_snapshot(&r.guard())?,
            serde_json::Map::new(),
        )
        .await?;
        Ok(r.version)
    }

    /// Removes an affiliation in the caller's transaction.
    pub(crate) async fn remove_contact_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        person_which: Which,
    ) -> Result<(), Failure> {
        let company = repo::read_company(tx, cx.principal(), which, false, true).await?;
        self.require_write(cx, &company.guard()).await?;
        let person = repo::read_person(tx, cx.principal(), person_which, false).await?;
        let before = contact_keys(tx, company.id).await?;
        let removed =
            sqlx::query("DELETE FROM crm.affiliation WHERE person_id = $1 AND company_id = $2")
                .bind(person.id)
                .bind(company.id)
                .execute(&mut **tx)
                .await?;
        if removed.rows_affected() == 0 {
            return Err(CrmError::NotFound.into());
        }
        self.sync_affiliation(tx, person.id, company.id, false)
            .await?;
        self.contacts_changed(tx, cx, &company, &before).await?;
        Ok(())
    }

    /// [`sync_works_at`](Self::sync_works_at) and the Directory's copy of the person's
    /// affiliations. Merges call `sync_works_at` and mirror both people themselves, in order.
    pub(crate) async fn sync_affiliation(
        &self,
        tx: &mut Tx,
        person: Uuid,
        company: Uuid,
        current: bool,
    ) -> Result<(), Failure> {
        self.sync_works_at(tx, person, company, current).await?;
        mirror::mirror_person(tx, self.dir(), person)
            .await
            .map(|_| ())
    }

    /// Mirrors a current affiliation as the system link `works_at` (person to company, D13); a
    /// former or removed affiliation removes it. Idempotent.
    pub(crate) async fn sync_works_at(
        &self,
        tx: &mut Tx,
        person: Uuid,
        company: Uuid,
        current: bool,
    ) -> Result<(), Failure> {
        if current {
            self.deps
                .graph
                .link(
                    tx,
                    Access::System,
                    NewLink {
                        from: person,
                        to: company,
                        kind: "works_at".to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await?;
        } else {
            self.deps
                .graph
                .unlink(
                    tx,
                    Access::System,
                    LinkKey {
                        from: person,
                        to: company,
                        kind: "works_at".to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await?;
        }
        Ok(())
    }

    /// When the company's set of current contacts (or its primary one) changed, bumps the
    /// company and emits `company.updated` with person keys only.
    pub(crate) async fn contacts_changed(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &CompanyRow,
        before: &[String],
    ) -> Result<(), Failure> {
        let after = contact_keys(tx, company.id).await?;
        if after == before {
            return Ok(());
        }
        let mut r = company.clone();
        r.version = next_version(company.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_company(tx, &r).await?;
        mirror::mirror_company_row(tx, self.dir(), r.id).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "contacts".to_owned(),
            FieldChange {
                from: json!(before),
                to: json!(after),
            },
        );
        self.emit(
            tx,
            "crm.company.updated",
            &r.key(),
            r.id,
            r.version,
            &CompanyUpdatedV1 { changes },
            acl_snapshot(&r.guard())?,
            companies::facets(&r),
        )
        .await
    }
}

/// A person's input after validation, reused when a retry or a race needs it again.
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    name: String,
    emails: Vec<Email>,
    phone: Option<String>,
    linkedin: Option<String>,
}

impl Prepared {
    /// A person made by matching: one address from a meeting. The address is not entered by the
    /// caller, so `dc:crm.pii` is not required.
    pub(crate) fn matched(name: &str, email: &str, match_key: &str) -> Self {
        Self {
            name: name.to_owned(),
            emails: vec![Email {
                email: email.to_owned(),
                match_key: match_key.to_owned(),
                primary: true,
            }],
            phone: None,
            linkedin: None,
        }
    }

    fn of(cx: &Ctx, input: &CreatePerson) -> Result<Self, CrmError> {
        let name = clean_name(&input.full_name)?;
        let has_pii =
            !input.emails.is_empty() || input.phone.is_some() || input.linkedin_url.is_some();
        if has_pii {
            require_pii(cx)?;
        }
        Ok(Self {
            name,
            emails: emails_of(&input.emails)?,
            phone: input.phone.as_deref().map(clean_phone).transpose()?,
            linkedin: input
                .linkedin_url
                .as_deref()
                .map(clean_linkedin)
                .transpose()?,
        })
    }
}

#[allow(dead_code)]
fn origin_default() -> Origin {
    Origin::Manual
}
