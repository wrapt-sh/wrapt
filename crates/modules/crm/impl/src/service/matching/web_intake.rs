//! The Web intake (DT5c D7, ADR-0082 "Callers", reviews M4 and M7): an identified visitor becomes
//! a person, a form for any real address and a sign-up only for a company that is in play. It
//! reuses the resolver of Meetings (`company_for`, `person_core`); the differences are the
//! policy, the origin, the caller `web` in the decision, idempotency by event id, and the optional
//! lead source.

use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_crm_api::{
    CompanyPatch, CreatePolicy, EntityRef, IntakeOutcome, IntakeVia, MatchRule, Origin,
    PERSON_TOUCH_RECORDED, PersonTouchRecordedV1, PersonTouchV1, TouchSummary, VisitorIdentified,
};
use wrapt_db::Tx;

use sqlx::Row;

use super::{Resolved, Who, rule_str};
use crate::{
    WEB_LEAD_SOURCE,
    matching::normalize::{NormalizedEmail, normalize_domain, normalize_email},
    repo::{Guard, Which},
    service::{Failure, Service, acl_snapshot, in_tx, invalid},
};

/// The longest self-reported answer kept, in characters.
const MAX_ANSWER_CHARS: usize = 500;

fn touch_v1(t: &TouchSummary) -> Option<PersonTouchV1> {
    let channel = t.channel.trim();
    let some = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let (source, medium, campaign) = (some(&t.source), some(&t.medium), some(&t.campaign));
    if channel.is_empty() && source.is_none() && medium.is_none() && campaign.is_none() {
        return None;
    }
    Some(PersonTouchV1 {
        channel: channel.to_owned(),
        source,
        medium,
        campaign,
        at: t.at,
    })
}

fn answer_of(v: &VisitorIdentified) -> Option<String> {
    let text = v.self_reported.as_deref()?.trim();
    (!text.is_empty()).then(|| text.chars().take(MAX_ANSWER_CHARS).collect())
}

/// The earlier of two touches (the first touch keeps the earliest); a touch with a time beats
/// one without.
fn earliest(old: Option<PersonTouchV1>, new: Option<PersonTouchV1>) -> Option<PersonTouchV1> {
    match (old, new) {
        (Some(o), Some(n)) => Some(match (o.at, n.at) {
            (Some(a), Some(b)) if b < a => n,
            (None, Some(_)) => n,
            _ => o,
        }),
        (o, n) => o.or(n),
    }
}

/// The later of two touches (the last touch keeps the newest).
fn newest(old: Option<PersonTouchV1>, new: Option<PersonTouchV1>) -> Option<PersonTouchV1> {
    match (old, new) {
        (Some(o), Some(n)) => Some(match (o.at, n.at) {
            (Some(a), Some(b)) if b >= a => n,
            (None, Some(_)) => n,
            _ => o,
        }),
        (o, n) => o.or(n),
    }
}

/// Merges the loser's touch row into the survivor's inside a person merge: a lone loser row is
/// re-pointed; two rows become one (earliest first touch, newest last touch, the survivor's
/// own answer first). Returns the loser's person id when a row was moved or folded.
pub(crate) async fn merge_touch(
    tx: &mut Tx,
    loser: Uuid,
    survivor: Uuid,
) -> Result<Option<Uuid>, Failure> {
    type Row = (
        Option<serde_json::Value>,
        Option<serde_json::Value>,
        Option<String>,
    );
    let from: Option<Row> = sqlx::query_as(
        "DELETE FROM crm.person_touch WHERE person_id = $1 \
         RETURNING first_touch, last_touch, self_reported",
    )
    .bind(loser)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((l_first, l_last, l_answer)) = from else {
        return Ok(None);
    };
    let into: Option<Row> = sqlx::query_as(
        "SELECT first_touch, last_touch, self_reported FROM crm.person_touch \
         WHERE person_id = $1 FOR UPDATE",
    )
    .bind(survivor)
    .fetch_optional(&mut **tx)
    .await?;
    let (s_first, s_last, s_answer) = into.unwrap_or_default();
    let parse = |j: Option<serde_json::Value>| {
        j.and_then(|j| serde_json::from_value::<PersonTouchV1>(j).ok())
    };
    let to_json = |t: Option<PersonTouchV1>| {
        t.map(serde_json::to_value)
            .transpose()
            .map_err(|_| Failure::Restart)
    };
    let first = to_json(earliest(parse(s_first), parse(l_first)))?;
    let last = to_json(newest(parse(s_last), parse(l_last)))?;
    let answer = s_answer.or(l_answer);
    sqlx::query(
        "INSERT INTO crm.person_touch (person_id, first_touch, last_touch, self_reported) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (person_id) DO UPDATE SET \
         first_touch = EXCLUDED.first_touch, last_touch = EXCLUDED.last_touch, \
         self_reported = EXCLUDED.self_reported, updated_at = now()",
    )
    .bind(survivor)
    .bind(first)
    .bind(last)
    .bind(answer)
    .execute(&mut **tx)
    .await?;
    Ok(Some(loser))
}

/// The `feed_event` part of an intake.
const PART: &str = "web.intake";

/// The caller recorded in `crm.match_decision`.
const CALLER: &str = "web";

/// `Web: <channel>` or `Web: <channel> / <source>`, at most 100 characters; `None` without a
/// channel.
fn lead_source_text(touch: &TouchSummary) -> Option<String> {
    let channel = touch.channel.trim();
    if channel.is_empty() {
        return None;
    }
    let mut text = format!("Web: {channel}");
    if let Some(source) = touch
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        text.push_str(" / ");
        text.push_str(source);
    }
    Some(text.chars().take(100).collect())
}

impl Service {
    pub(crate) async fn web_intake_in(
        &self,
        cx: &Ctx,
        visitor: VisitorIdentified,
    ) -> Result<IntakeOutcome, Failure> {
        self.module_access(cx, Action::Write)?;
        let bad = || invalid("/email", "The value must be an email address.");
        let n = normalize_email(&visitor.email).map_err(|_| bad())?;
        let who = Who {
            host: n.domain.clone(),
            domain: normalize_domain(&n.domain).map_err(|_| bad())?,
            email: Some(n.clone()),
        };
        let project = self.project(cx, true).await?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, n, who, visitor) = (
                s.clone(),
                caller.clone(),
                n.clone(),
                who.clone(),
                visitor.clone(),
            );
            Box::pin(async move { s.web_intake_tx(tx, &cx, project, &n, &who, &visitor).await })
        })
        .await
    }

    async fn web_intake_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        n: &NormalizedEmail,
        who: &Who,
        v: &VisitorIdentified,
    ) -> Result<IntakeOutcome, Failure> {
        // The event id and the write share this transaction: a retry after a rollback starts
        // clean, a second delivery after a commit finds the row.
        let fresh = sqlx::query(
            "INSERT INTO crm.feed_event (event_id, part, applied_at) VALUES ($1, $2, $3) \
             ON CONFLICT DO NOTHING",
        )
        .bind(v.event_id)
        .bind(PART)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        if fresh.rows_affected() == 0 {
            return Ok(IntakeOutcome {
                person: None,
                company: None,
                created: false,
                rule: MatchRule::NoMatch,
                duplicate: true,
            });
        }
        let company = self.company_for(tx, cx, project, who).await?;
        let domain_rule = company.resolution.rule;
        if matches!(
            domain_rule,
            MatchRule::Internal | MatchRule::Ignored | MatchRule::Disposable
        ) {
            self.web_decision(tx, cx, n, v, None, domain_rule).await?;
            return Ok(nothing(domain_rule));
        }
        let policy = match v.via {
            IntakeVia::Form => CreatePolicy::Always,
            IntakeVia::Signup => match &company.hit {
                Some(hit) if self.in_play(tx, hit.id).await? => CreatePolicy::IfCompanyKnown,
                _ => CreatePolicy::Never,
            },
        };
        let (resolution, person_id) = self
            .person_core(
                tx,
                cx,
                project,
                n,
                v.name.as_deref(),
                policy,
                &company,
                Origin::WebForm,
            )
            .await?;
        if resolution.rule == MatchRule::Erased {
            self.web_decision(tx, cx, n, v, None, MatchRule::Erased)
                .await?;
            return Ok(nothing(MatchRule::Erased));
        }
        // A person created without a company says why: free mail, an unknown business domain.
        let rule = if resolution.created && company.hit.is_none() {
            domain_rule
        } else {
            resolution.rule
        };
        self.web_decision(tx, cx, n, v, resolution.person.as_ref(), rule)
            .await?;
        if let Some(id) = person_id {
            sqlx::query("UPDATE crm.person SET last_seen_at = $2 WHERE id = $1")
                .bind(id)
                .bind(cx.now())
                .execute(&mut **tx)
                .await?;
            self.lead_source(tx, cx, &company, v.first_touch.as_ref())
                .await?;
            self.record_touch(tx, cx, id, v).await?;
        }
        Ok(IntakeOutcome {
            person: resolution.person,
            company: resolution.company,
            created: resolution.created,
            rule,
            duplicate: false,
        })
    }

    /// Stores the visitor's touches and answer for the person (the earliest first touch, the
    /// newest last touch, the newest answer) and emits `crm.person.touch_recorded`. Nothing for
    /// an erased person or a visitor without a touch and without an answer. The caller has
    /// passed the `feed_event` gate, so a replay never gets here.
    async fn record_touch(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        person: Uuid,
        v: &VisitorIdentified,
    ) -> Result<(), Failure> {
        let (first, last, answer) = (
            v.first_touch.as_ref().and_then(touch_v1),
            v.last_touch.as_ref().and_then(touch_v1),
            answer_of(v),
        );
        if first.is_none() && last.is_none() && answer.is_none() {
            return Ok(());
        }
        let Some(row) = sqlx::query(
            "SELECT number, version, status, visibility, acl_principals, data_class, project_id \
             FROM crm.person WHERE id = $1 FOR NO KEY UPDATE",
        )
        .bind(person)
        .fetch_optional(&mut **tx)
        .await?
        else {
            return Ok(());
        };
        let status: String = row.try_get("status")?;
        if status == "erased" {
            return Ok(());
        }
        let old: Option<(
            Option<serde_json::Value>,
            Option<serde_json::Value>,
            Option<String>,
        )> = sqlx::query_as(
            "SELECT first_touch, last_touch, self_reported FROM crm.person_touch \
                 WHERE person_id = $1 FOR UPDATE",
        )
        .bind(person)
        .fetch_optional(&mut **tx)
        .await?;
        let (old_first, old_last, old_answer) = old.unwrap_or_default();
        let parse = |j: Option<serde_json::Value>| {
            j.and_then(|j| serde_json::from_value::<PersonTouchV1>(j).ok())
        };
        let first = earliest(parse(old_first), first);
        let last = newest(parse(old_last), last);
        let answer = answer.or(old_answer);
        let to_json = |t: &Option<PersonTouchV1>| {
            t.as_ref()
                .map(serde_json::to_value)
                .transpose()
                .map_err(|_| Failure::Restart)
        };
        sqlx::query(
            "INSERT INTO crm.person_touch (person_id, first_touch, last_touch, self_reported, \
             updated_at) VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (person_id) DO UPDATE SET first_touch = EXCLUDED.first_touch, \
             last_touch = EXCLUDED.last_touch, self_reported = EXCLUDED.self_reported, \
             updated_at = EXCLUDED.updated_at",
        )
        .bind(person)
        .bind(to_json(&first)?)
        .bind(to_json(&last)?)
        .bind(&answer)
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        let number: i64 = row.try_get("number")?;
        let key = format!("{}-{number}", wrapt_crm_api::PERSON);
        let visibility: String = row.try_get("visibility")?;
        let principals: Vec<Uuid> = row.try_get("acl_principals")?;
        let data_class: Option<String> = row.try_get("data_class")?;
        let mut acl = acl_snapshot(&Guard {
            id: person,
            project: row.try_get("project_id")?,
            visibility: &visibility,
            acl_principals: &principals,
            data_class: data_class.as_deref(),
        })?;
        // The answer is personal text: the event is readable only with `crm.pii` (ADR-0019).
        let mut classes = acl
            .required_classes()
            .unwrap_or_else(|_| DataClassSet::empty());
        classes.insert(DataClass::CrmPii);
        acl = acl.with_classes(classes);
        self.emit(
            tx,
            PERSON_TOUCH_RECORDED,
            &key,
            person,
            row.try_get("version")?,
            &PersonTouchRecordedV1 {
                person: key.clone(),
                person_id: person,
                first_touch: first,
                last_touch: last,
                self_reported: answer,
                event_id: v.event_id,
            },
            acl,
            serde_json::Map::new(),
        )
        .await?;
        Ok(())
    }

    /// Whether a sign-up may create a person at this company: it has an open deal, or it pays
    /// (the summary's `billing_status` is `paying` or `past_due`).
    async fn in_play(&self, tx: &mut Tx, company: Uuid) -> Result<bool, Failure> {
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM crm.deal WHERE company_id = $1 AND status = 'open' \
                 AND deleted_at IS NULL) \
             OR COALESCE((SELECT billing_status IN ('paying', 'past_due') \
                 FROM crm.company_summary WHERE company_id = $1), false)",
        )
        .bind(company)
        .fetch_one(&mut **tx)
        .await?)
    }

    async fn web_decision(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        n: &NormalizedEmail,
        v: &VisitorIdentified,
        person: Option<&EntityRef>,
        rule: MatchRule,
    ) -> Result<(), Failure> {
        sqlx::query(
            "INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, caller_ref, \
             result_ref, rule, at) VALUES ($1,'email',$2,$3,$4,$5,$6,$7)",
        )
        .bind(Uuid::now_v7())
        .bind(&n.email)
        .bind(CALLER)
        .bind(&v.namespace)
        .bind(person.map(|p| p.key.as_str()))
        .bind(rule_str(rule))
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// With `crm.web_lead_source` on, a company without a `source` gets the visitor's first touch
    /// (product decision, WEB-FR-35). A written source is never replaced. The write is the CRM's
    /// own company update, so it has the usual provenance (`system`) and event.
    async fn lead_source(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        touch: Option<&TouchSummary>,
    ) -> Result<(), Failure> {
        let (Some(hit), Some(text)) = (&company.hit, touch.and_then(lead_source_text)) else {
            return Ok(());
        };
        if !self.deps.settings.is_on(&WEB_LEAD_SOURCE, cx.principal()) {
            return Ok(());
        }
        // Locked first (the same lock the update takes), so a concurrent intake or manual edit
        // is seen, not overwritten.
        let current: Option<String> =
            sqlx::query_scalar("SELECT source FROM crm.company WHERE id = $1 FOR NO KEY UPDATE")
                .bind(hit.id)
                .fetch_one(&mut **tx)
                .await?;
        if current.is_some_and(|s| !s.trim().is_empty()) {
            return Ok(());
        }
        self.update_company_tx(
            tx,
            cx,
            Which::Id(hit.id),
            CompanyPatch::default(),
            None,
            None,
            Some(Some(text)),
            None,
        )
        .await?;
        Ok(())
    }
}

fn nothing(rule: MatchRule) -> IntakeOutcome {
    IntakeOutcome {
        person: None,
        company: None,
        created: false,
        rule,
        duplicate: false,
    }
}
