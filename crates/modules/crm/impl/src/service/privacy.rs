//! The CRM's privacy handler (CC4 H1, D17, C15), interim until SV7. Everything runs as the
//! system actor. `erase` leaves a tombstone, pseudonymises the shared records, redacts the
//! CRM-owned copies that keep their fences and stores only a keyed hash of the
//! person's addresses; `expire` is non-destructive (review B3, ADR-0019 section 2).

use std::collections::BTreeSet;

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp, actor::ActorKind};
use wrapt_crm_api::{
    CrmError, CrmPrivacy, Cutoffs, EraseMode, EraseReport, ExpireReport, ExportBundle, Finding,
    PERSON, SubjectIdentifiers,
};
use wrapt_db::Tx;
use wrapt_graph::EntityMetaPatch;

use super::{Failure, Service, in_tx_exempt as in_tx};
use crate::directory::mirror;
use crate::{
    matching::{erased::key_hash, normalize::normalize_email},
    repo::{self, Which},
};

/// What replaces a person's values in the CRM's ledgers and replay records.
const ERASED: &str = "[erased]";
/// What replaces a person in shared records, such as a match decision or a timeline payload.
const EXTERNAL: &str = "External participant";
/// The graph title of a tombstone.
const TITLE: &str = "Erased person";

/// Keys that hold a person's own values inside a record that is known to be about the person.
fn is_person_key(key: &str) -> bool {
    matches!(
        key,
        "full_name"
            | "name"
            | "person_name"
            | "email"
            | "emails"
            | "phone"
            | "linkedin_url"
            | "title"
            | "custom"
    ) || key.starts_with("custom.")
}

pub(crate) struct Privacy {
    service: Service,
}

impl Privacy {
    pub(crate) fn new(service: Service) -> Self {
        Self { service }
    }
}

fn system_only(cx: &Ctx) -> Result<(), CrmError> {
    if cx.actor().kind() == ActorKind::System {
        Ok(())
    } else {
        Err(CrmError::Forbidden)
    }
}

/// One person the request is about.
struct Found {
    id: Uuid,
    number: i64,
    status: String,
    name: Option<String>,
    phone: Option<String>,
    linkedin: Option<String>,
}

impl Found {
    fn key(&self) -> String {
        format!("{PERSON}-{}", self.number)
    }
}

/// The persons and identifiers a request resolves to.
struct Subject {
    persons: Vec<Found>,
    /// Lowercase addresses: the persons' own and the ones named by the request.
    emails: BTreeSet<String>,
    /// The normalised match keys of those addresses.
    keys: BTreeSet<String>,
}

impl Subject {
    fn ids(&self) -> Vec<Uuid> {
        self.persons.iter().map(|p| p.id).collect()
    }

    /// Free text that identifies the person: addresses, phone numbers, profile links and names.
    fn needles(&self) -> Vec<String> {
        let mut out: Vec<String> = self.emails.iter().cloned().collect();
        for p in &self.persons {
            out.extend(
                p.phone
                    .iter()
                    .chain(p.linkedin.iter())
                    .chain(p.name.iter())
                    .cloned(),
            );
        }
        out
    }

    /// Strings that mark a record as being about the person.
    fn markers(&self) -> Vec<String> {
        self.persons
            .iter()
            .flat_map(|p| [p.key(), p.id.to_string()])
            .collect()
    }

    fn knows_email(&self, email: &str) -> bool {
        let lower = email.trim().to_lowercase();
        self.emails.contains(&lower)
            || normalize_email(&lower).is_ok_and(|n| self.keys.contains(&n.match_key))
    }

    /// `ILIKE` patterns for the records that may mention the person.
    fn patterns(&self) -> Vec<String> {
        let escape = |s: &str| {
            let s = s
                .replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_");
            format!("%{s}%")
        };
        self.needles().iter().map(|s| escape(s)).collect()
    }

    fn marker_patterns(&self) -> Vec<String> {
        self.markers()
            .iter()
            .map(|m| format!("%\"{m}\"%"))
            .collect()
    }
}

async fn resolve(tx: &mut Tx, subject: &SubjectIdentifiers) -> Result<Subject, Failure> {
    let mut ids: BTreeSet<Uuid> = BTreeSet::new();
    let mut emails = BTreeSet::new();
    let mut keys = BTreeSet::new();
    for reference in &subject.person_refs {
        let Some(which) = repo::parse_key(PERSON, reference) else {
            continue;
        };
        let id: Option<Uuid> = match which {
            Which::Number(n) => {
                sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
                    .bind(n)
                    .fetch_optional(&mut **tx)
                    .await?
            }
            Which::Id(id) => {
                sqlx::query_scalar("SELECT id FROM crm.person WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?
            }
        };
        ids.extend(id);
    }
    for email in &subject.emails {
        let lower = email.trim().to_lowercase();
        let key = normalize_email(&lower).ok();
        emails.insert(
            key.as_ref()
                .map_or_else(|| lower.clone(), |k| k.email.clone()),
        );
        let found: Vec<Uuid> = sqlx::query_scalar(
            "SELECT DISTINCT person_id FROM crm.person_email WHERE email = $1 OR match_key = $2",
        )
        .bind(&lower)
        .bind(
            key.as_ref()
                .map_or(lower.as_str(), |k| k.match_key.as_str()),
        )
        .fetch_all(&mut **tx)
        .await?;
        ids.extend(found);
        if let Some(k) = key {
            keys.insert(k.match_key);
        }
    }
    // A merged identity is every person linked by `merged_into_id`, in both directions: the
    // survivor and each person merged into it (CC6 D8). Merges flatten chains, but the walk
    // does not rely on it.
    loop {
        let known: Vec<Uuid> = ids.iter().copied().collect();
        let more: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM crm.person WHERE merged_into_id = ANY($1) \
             UNION SELECT merged_into_id FROM crm.person \
                   WHERE id = ANY($1) AND merged_into_id IS NOT NULL",
        )
        .bind(&known)
        .fetch_all(&mut **tx)
        .await?;
        ids.extend(more);
        if ids.len() == known.len() {
            break;
        }
    }
    let mut persons = Vec::new();
    for id in ids {
        let row = sqlx::query(
            "SELECT id, number, status, full_name, phone, linkedin_url FROM crm.person WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        persons.push(Found {
            id: row.try_get("id")?,
            number: row.try_get("number")?,
            status: row.try_get("status")?,
            name: row.try_get("full_name")?,
            phone: row.try_get("phone")?,
            linkedin: row.try_get("linkedin_url")?,
        });
        let own: Vec<(String, String)> =
            sqlx::query_as("SELECT email, match_key FROM crm.person_email WHERE person_id = $1")
                .bind(id)
                .fetch_all(&mut **tx)
                .await?;
        for (email, key) in own {
            emails.insert(email.to_lowercase());
            keys.insert(key);
        }
    }
    persons.sort_by_key(|p| p.number);
    Ok(Subject {
        persons,
        emails,
        keys,
    })
}

/// A record of one store that holds the person's data.
struct Item {
    store: &'static str,
    reference: String,
    description: &'static str,
    /// The primary key of the row, for the erase.
    pk: Vec<String>,
    doc: Value,
}

fn item(
    store: &'static str,
    reference: String,
    description: &'static str,
    pk: Vec<String>,
    doc: Value,
) -> Item {
    Item {
        store,
        reference,
        description,
        pk,
        doc,
    }
}

/// Everything the CRM holds about the subject.
async fn gather(tx: &mut Tx, s: &Subject) -> Result<Vec<Item>, Failure> {
    let ids = s.ids();
    let mut out = Vec::new();
    for p in &s.persons {
        let doc: Value = sqlx::query_scalar(
            "SELECT to_jsonb(p) - 'acl_principals' FROM crm.person p WHERE p.id = $1",
        )
        .bind(p.id)
        .fetch_one(&mut **tx)
        .await?;
        out.push(item(
            "person",
            p.key(),
            "The person record",
            vec![p.id.to_string()],
            doc,
        ));
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(e) FROM crm.person_email e WHERE e.person_id = $1 ORDER BY e.email",
        )
        .bind(p.id)
        .fetch_all(&mut **tx)
        .await?;
        for doc in rows {
            let email = doc["email"].as_str().unwrap_or_default().to_owned();
            out.push(item(
                "person_email",
                p.key(),
                "An email address",
                vec![email],
                doc,
            ));
        }
        let rows: Vec<(i64, Value)> = sqlx::query_as(
            "SELECT c.number, to_jsonb(a) FROM crm.affiliation a JOIN crm.company c ON c.id = a.company_id \
             WHERE a.person_id = $1 ORDER BY c.number",
        )
        .bind(p.id)
        .fetch_all(&mut **tx)
        .await?;
        for (company, mut doc) in rows {
            doc["company"] = json!(format!("C-{company}"));
            out.push(item(
                "affiliation",
                p.key(),
                "A company affiliation",
                vec![p.id.to_string(), company.to_string()],
                doc,
            ));
        }
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(f) FROM crm.field_source f WHERE f.entity_id = $1 ORDER BY f.field_key",
        )
        .bind(p.id)
        .fetch_all(&mut **tx)
        .await?;
        for doc in rows {
            let field = doc["field_key"].as_str().unwrap_or_default().to_owned();
            out.push(item(
                "field_source",
                format!("{}.{field}", p.key()),
                "Where a field value came from",
                vec![p.id.to_string(), field],
                doc,
            ));
        }
        let rows: Vec<Value> =
            sqlx::query_scalar("SELECT to_jsonb(t) FROM crm.person_touch t WHERE t.person_id = $1")
                .bind(p.id)
                .fetch_all(&mut **tx)
                .await?;
        for doc in rows {
            out.push(item(
                "person_touch",
                p.key(),
                "The visitor's touches and self-reported answer",
                vec![p.id.to_string()],
                doc,
            ));
        }
    }
    // The merge records of the identity: its own person records, and the affiliation entries
    // inside company-merge snapshots (CC6 D8).
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT id, to_jsonb(m) FROM crm.merge_record m WHERE entity = 'person' \
         AND (from_id = ANY($1) OR into_id = ANY($1)) ORDER BY at, id",
    )
    .bind(&ids)
    .fetch_all(&mut **tx)
    .await?;
    for (id, doc) in rows {
        out.push(item(
            "merge_record",
            id.to_string(),
            "A person merge record",
            vec![id.to_string()],
            doc,
        ));
    }
    let id_patterns: Vec<String> = ids.iter().map(|i| format!("%{i}%")).collect();
    let rows: Vec<(Uuid, Value)> = sqlx::query_as(
        "SELECT id, snapshot FROM crm.merge_record WHERE entity = 'company' \
         AND snapshot::text LIKE ANY($1) ORDER BY at, id",
    )
    .bind(&id_patterns)
    .fetch_all(&mut **tx)
    .await?;
    for (record, snapshot) in rows {
        for side in ["from", "into"] {
            let entries = snapshot[side]["affiliations"].as_array();
            for entry in entries.into_iter().flatten() {
                let Some(person) = entry["person_id"]
                    .as_str()
                    .and_then(|p| Uuid::parse_str(p).ok())
                    .filter(|p| ids.contains(p))
                else {
                    continue;
                };
                let mut doc = entry.clone();
                doc["merge_record"] = json!(record);
                doc["side"] = json!(side);
                out.push(item(
                    "merge_record",
                    format!("{record}/{side}"),
                    "An affiliation inside a company merge snapshot",
                    vec![record.to_string(), side.to_owned(), person.to_string()],
                    doc,
                ));
            }
        }
    }
    // Overrides and decisions about an address, whatever its spelling.
    for (store, description) in [
        (
            "match_override",
            "A manual matching decision about an address",
        ),
        ("match_decision", "A matching decision about an address"),
    ] {
        let sql = if store == "match_override" {
            "SELECT id, subject_key, to_jsonb(m) FROM crm.match_override m WHERE subject_kind = 'email'"
        } else {
            "SELECT id, subject_key, to_jsonb(m) FROM crm.match_decision m WHERE subject_kind = 'email'"
        };
        let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(sql).fetch_all(&mut **tx).await?;
        for (id, key, doc) in rows {
            if s.knows_email(&key) {
                out.push(item(
                    store,
                    id.to_string(),
                    description,
                    vec![id.to_string()],
                    doc,
                ));
            }
        }
    }
    let (needles, markers) = (s.patterns(), s.marker_patterns());
    if !needles.is_empty() || !markers.is_empty() {
        let rows: Vec<(Uuid, Option<Uuid>, Value)> = sqlx::query_as(
            "SELECT id, person_id, to_jsonb(t) FROM crm.timeline_item t \
             WHERE person_id = ANY($1) OR payload::text ILIKE ANY($2)",
        )
        .bind(&ids)
        .bind(&needles)
        .fetch_all(&mut **tx)
        .await?;
        for (id, _, doc) in rows {
            out.push(item(
                "timeline_item",
                id.to_string(),
                "A timeline entry that names the person",
                vec![id.to_string()],
                doc,
            ));
        }
        let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(
            "SELECT proposal_id, operation, result FROM crm.apply_ledger \
             WHERE result IS NOT NULL AND (result::text ILIKE ANY($1) OR result::text LIKE ANY($2))",
        )
        .bind(&needles)
        .bind(&markers)
        .fetch_all(&mut **tx)
        .await?;
        for (id, op, doc) in rows {
            out.push(item(
                "apply_ledger",
                format!("{id}/{op}"),
                "The recorded result of an applied proposal",
                vec![id.to_string(), op],
                doc,
            ));
        }
        let rows: Vec<(String, String, Value)> = sqlx::query_as(
            "SELECT actor_key, idempotency_key, result FROM crm.tool_request \
             WHERE result::text ILIKE ANY($1) OR result::text LIKE ANY($2)",
        )
        .bind(&needles)
        .bind(&markers)
        .fetch_all(&mut **tx)
        .await?;
        for (actor, key, doc) in rows {
            out.push(item(
                "tool_request",
                format!("{actor}/{key}"),
                "The replayable result of an agent tool call",
                vec![actor, key],
                doc,
            ));
        }
    }
    Ok(out)
}

/// Replaces the person's identifying text in `value`; `known` marks a record that is about the
/// person, where the person's own keys are replaced whatever they hold. Returns whether anything
/// changed.
fn scrub(value: &mut Value, s: &Subject, known: bool, with: &str) -> bool {
    match value {
        Value::String(text) => {
            let replaced = replace_text(text, s, with);
            if let Some(new) = replaced {
                *text = new;
                true
            } else {
                false
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .fold(false, |c, v| scrub(v, s, known, with) | c),
        Value::Object(map) => {
            let mut changed = false;
            for (key, v) in map.iter_mut() {
                if known && is_person_key(key) && !v.is_null() && *v != json!(with) {
                    *v = json!(with);
                    changed = true;
                } else {
                    changed |= scrub(v, s, known, with);
                }
            }
            changed
        }
        _ => false,
    }
}

fn replace_text(text: &str, s: &Subject, with: &str) -> Option<String> {
    let mut out = text.to_owned();
    let mut changed = false;
    for needle in s.needles() {
        if needle.is_empty() {
            continue;
        }
        // ASCII case folding keeps byte offsets, so the match positions index the original.
        let lower = out.to_ascii_lowercase();
        let pattern = needle.to_ascii_lowercase();
        if !lower.contains(&pattern) {
            continue;
        }
        let mut next = String::with_capacity(out.len());
        let mut at = 0;
        while let Some(found) = lower[at..].find(&pattern) {
            next.push_str(&out[at..at + found]);
            next.push_str(with);
            at += found + pattern.len();
        }
        next.push_str(&out[at..]);
        out = next;
        changed = true;
    }
    changed.then_some(out)
}

/// Whether the record names the person by key or id (it is about them).
fn about(value: &Value, s: &Subject) -> bool {
    match value {
        Value::String(text) => s.markers().iter().any(|m| m == text),
        Value::Array(items) => items.iter().any(|v| about(v, s)),
        Value::Object(map) => map.values().any(|v| about(v, s)),
        _ => false,
    }
}

async fn erase_person(service: &Service, tx: &mut Tx, cx: &Ctx, p: &Found) -> Result<(), Failure> {
    if p.status != "erased" {
        sqlx::query(
            "UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL, \
             title = NULL, custom = '{}', version = version + 1, updated_at = $2, updated_via = $3 WHERE id = $1",
        )
        .bind(p.id)
        .bind(cx.now())
        .bind(serde_json::to_value(cx.actor()).map_err(|_| Failure::Restart)?)
        .execute(&mut **tx)
        .await?;
        // A merged person's graph row is a tombstone that refuses updates; its erase clears
        // the title anyway (CC6 D8).
        // After a failed plugin purge the entity may already be purged (a tombstone with its
        // content cleared): there is nothing left to update or erase in the graph.
        let gone = |e: &wrapt_graph::GraphError| {
            matches!(
                e,
                wrapt_graph::GraphError::NotFound | wrapt_graph::GraphError::InvalidState(_)
            )
        };
        if p.status != "merged" {
            match service
                .deps
                .graph
                .update_entity(
                    tx,
                    p.id,
                    EntityMetaPatch {
                        title: Some(TITLE.to_owned()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await
            {
                Err(e) if gone(&e) => {}
                other => {
                    other?;
                }
            }
        }
        match service.deps.graph.erase(tx, p.id).await {
            Err(e) if gone(&e) => {}
            other => other?,
        }
    }
    sqlx::query("DELETE FROM crm.person_email WHERE person_id = $1")
        .bind(p.id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM crm.affiliation WHERE person_id = $1")
        .bind(p.id)
        .execute(&mut **tx)
        .await?;
    // The self-reported answer is personal text (CM3a).
    sqlx::query("DELETE FROM crm.person_touch WHERE person_id = $1")
        .bind(p.id)
        .execute(&mut **tx)
        .await?;
    mirror::mirror_erased(tx, service.dir(), p.id).await?;
    sqlx::query(
        "UPDATE crm.field_source SET evidence = to_jsonb($2::text) WHERE entity_id = $1 AND evidence IS NOT NULL",
    )
    .bind(p.id)
    .bind(ERASED)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Scrubs what the CRM keeps about the subject outside the person's own rows: person merge
/// records and match overrides go, the subject's keys in match decisions become external, and
/// the text that names them in timeline items, apply-ledger and tool-request results and company
/// merge snapshots is redacted. It records no erased identifier.
async fn scrub_items(
    tx: &mut Tx,
    dir: &dyn wrapt_directory_api::DirectoryWrites,
    s: &Subject,
    items: &[Item],
    now: Timestamp,
) -> Result<(), Failure> {
    let mut redact: BTreeSet<Uuid> = BTreeSet::new();
    for it in items {
        match it.store {
            "merge_record" if it.pk.len() == 1 => {
                sqlx::query("DELETE FROM crm.merge_record WHERE id = $1 AND entity = 'person'")
                    .bind(uuid(&it.pk[0])?)
                    .execute(&mut **tx)
                    .await?;
            }
            "merge_record" => {
                redact.insert(uuid(&it.pk[0])?);
            }
            "match_override" => {
                let id = uuid(&it.pk[0])?;
                sqlx::query("DELETE FROM crm.match_override WHERE id = $1")
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
                crate::directory::rules::forget_overrides(tx, dir, &[id]).await?;
            }
            "match_decision" => {
                sqlx::query("UPDATE crm.match_decision SET subject_key = $2 WHERE id = $1")
                    .bind(uuid(&it.pk[0])?)
                    .bind(EXTERNAL)
                    .execute(&mut **tx)
                    .await?;
            }
            "timeline_item" => {
                let id = uuid(&it.pk[0])?;
                let (mut payload, person): (Value, Option<Uuid>) = sqlx::query_as(
                    "SELECT payload, person_id FROM crm.timeline_item WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&mut **tx)
                .await?;
                let known = person.is_some_and(|p| s.ids().contains(&p));
                if scrub(&mut payload, s, known, EXTERNAL) {
                    sqlx::query(
                        "UPDATE crm.timeline_item SET payload = $2, updated_at = $3 WHERE id = $1",
                    )
                    .bind(id)
                    .bind(payload)
                    .bind(now)
                    .execute(&mut **tx)
                    .await?;
                }
            }
            "apply_ledger" => {
                let mut result = it.doc.clone();
                let known = about(&result, s);
                if scrub(&mut result, s, known, ERASED) {
                    sqlx::query("UPDATE crm.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2")
                        .bind(uuid(&it.pk[0])?)
                        .bind(&it.pk[1])
                        .bind(result)
                        .execute(&mut **tx)
                        .await?;
                }
            }
            "tool_request" => {
                let mut result = it.doc.clone();
                let known = about(&result, s);
                if scrub(&mut result, s, known, ERASED) {
                    sqlx::query("UPDATE crm.tool_request SET result = $3 WHERE actor_key = $1 AND idempotency_key = $2")
                        .bind(&it.pk[0])
                        .bind(&it.pk[1])
                        .bind(result)
                        .execute(&mut **tx)
                        .await?;
                }
            }
            _ => {}
        }
    }
    // Company-merge snapshots keep everything but the identity's entries (CC6 D8).
    let people: Vec<String> = s.ids().iter().map(Uuid::to_string).collect();
    for record in redact {
        redact_snapshot(tx, record, &people).await?;
    }
    Ok(())
}

/// The scrub of a retention purge (the trashed person leaves with the rows the purge deletes
/// itself): the retained mentions of the person's merged identity are redacted as an erasure
/// would, but no identifier is remembered, so the person can be created again later.
pub(crate) async fn scrub_before_purge(
    tx: &mut Tx,
    dir: &dyn wrapt_directory_api::DirectoryWrites,
    person_key: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    let request = SubjectIdentifiers {
        emails: Vec::new(),
        person_refs: vec![person_key.to_owned()],
    };
    let subject = resolve(tx, &request).await?;
    let items = gather(tx, &subject).await?;
    scrub_items(tx, dir, &subject, &items, now).await
}

impl Service {
    async fn erase_subject(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        request: &SubjectIdentifiers,
    ) -> Result<Vec<String>, Failure> {
        // Merges hold this shared; taking it exclusive first means the identity, its snapshots
        // and its identifiers are read after every in-flight merge has committed.
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(super::merge::MERGE_ERASURE_LOCK)
            .execute(&mut **tx)
            .await?;
        let s = resolve(tx, request).await?;
        let items = gather(tx, &s).await?;
        let key: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT key FROM crm.erasure_key WHERE id = 1")
                .fetch_optional(&mut **tx)
                .await?;
        let Some(key) = key else {
            // The erasure key is deleted by a purge as its last step: with no key and nothing
            // that matches there is nothing to erase (the plugin is purged).
            return if s.persons.is_empty() && items.is_empty() {
                Ok(Vec::new())
            } else {
                Err(CrmError::Unavailable.into())
            };
        };
        for k in &s.keys {
            sqlx::query(
                "INSERT INTO crm.erased_identifier (key_hash, erased_at) VALUES ($1, $2) ON CONFLICT DO NOTHING",
            )
            .bind(key_hash(&key, k))
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        }
        scrub_items(tx, self.dir(), &s, &items, cx.now()).await?;
        // The persons last: the redactions above matched on the values they held.
        for p in &s.persons {
            erase_person(self, tx, cx, p).await?;
        }
        Ok(s.persons.iter().map(Found::key).collect())
    }
}

/// Removes the entries about `people` (person ids) from a company merge record: the affiliation
/// rows of both snapshot sides, the ids in `moved` and the rows of the undo data
/// (`moved.before` and `moved.after`: affiliations, titles included, and timeline items of the
/// person). Everything else stays.
async fn redact_snapshot(tx: &mut Tx, record: Uuid, people: &[String]) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE crm.merge_record SET \
           snapshot = (SELECT jsonb_object_agg(e.k, CASE \
                 WHEN e.k IN ('from', 'into') AND jsonb_typeof(e.v) = 'object' AND e.v ? 'affiliations' \
                 THEN jsonb_set(e.v, '{affiliations}', COALESCE((SELECT jsonb_agg(a) \
                        FROM jsonb_array_elements(e.v->'affiliations') a \
                        WHERE NOT ((a->>'person_id') = ANY($2))), '[]'::jsonb)) \
                 ELSE e.v END) \
               FROM jsonb_each(snapshot) AS e(k, v)), \
           moved = (SELECT COALESCE(jsonb_object_agg(e.k, CASE \
                 WHEN jsonb_typeof(e.v) = 'array' \
                      AND e.k IN ('affiliation', 'affiliation_merged', 'demoted_primary_contact') \
                 THEN COALESCE((SELECT jsonb_agg(x) FROM jsonb_array_elements(e.v) x \
                        WHERE NOT ((x #>> '{}') = ANY($2))), '[]'::jsonb) \
                 WHEN e.k IN ('before', 'after') AND jsonb_typeof(e.v) = 'object' \
                 THEN (SELECT COALESCE(jsonb_object_agg(f.k, CASE \
                         WHEN f.k IN ('affiliation', 'timeline_item') \
                              AND jsonb_typeof(f.v) = 'array' \
                         THEN COALESCE((SELECT jsonb_agg(x) FROM jsonb_array_elements(f.v) x \
                                WHERE (x->>'person_id') IS NULL \
                                   OR NOT ((x->>'person_id') = ANY($2))), '[]'::jsonb) \
                         ELSE f.v END), '{}'::jsonb) \
                       FROM jsonb_each(e.v) AS f(k, v)) \
                 ELSE e.v END), '{}'::jsonb) \
               FROM jsonb_each(moved) AS e(k, v)) \
         WHERE id = $1 AND entity = 'company'",
    )
    .bind(record)
    .bind(people)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

fn uuid(text: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(text).map_err(|_| Failure::Restart)
}

#[async_trait]
impl CrmPrivacy for Privacy {
    fn module(&self) -> &'static str {
        wrapt_crm_api::MODULE
    }

    async fn find(&self, cx: &Ctx, subject: &SubjectIdentifiers) -> Result<Vec<Finding>, CrmError> {
        system_only(cx)?;
        let request = subject.clone();
        Ok(in_tx(&self.service.deps.db.clone(), cx, move |tx| {
            let request = request.clone();
            Box::pin(async move {
                let subject = resolve(tx, &request).await?;
                Ok(gather(tx, &subject)
                    .await?
                    .into_iter()
                    .map(|i| Finding {
                        store: i.store.to_owned(),
                        reference: i.reference,
                        description: i.description.to_owned(),
                    })
                    .collect())
            })
        })
        .await?)
    }

    async fn export(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
    ) -> Result<ExportBundle, CrmError> {
        system_only(cx)?;
        let request = subject.clone();
        Ok(in_tx(&self.service.deps.db.clone(), cx, move |tx| {
            let request = request.clone();
            Box::pin(async move {
                let subject = resolve(tx, &request).await?;
                let mut documents: Vec<Value> = Vec::new();
                for it in gather(tx, &subject).await? {
                    match documents.iter_mut().find(|d| d["store"] == it.store) {
                        Some(d) => {
                            if let Some(rows) = d["rows"].as_array_mut() {
                                rows.push(it.doc);
                            }
                        }
                        None => documents.push(json!({"store": it.store, "rows": [it.doc]})),
                    }
                }
                Ok(ExportBundle { documents })
            })
        })
        .await?)
    }

    async fn erase(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
        _mode: EraseMode,
    ) -> Result<EraseReport, CrmError> {
        // Both modes leave the same tombstone: the person's own records are removed and the
        // shared ones are pseudonymised (D17), so the mode changes nothing here.
        system_only(cx)?;
        let (s, caller, request) = (self.service.clone(), cx.clone(), subject.clone());
        let subjects = in_tx(&self.service.deps.db.clone(), cx, move |tx| {
            let (s, cx, request) = (s.clone(), caller.clone(), request.clone());
            Box::pin(async move { s.erase_subject(tx, &cx, &request).await })
        })
        .await?;
        Ok(EraseReport { subjects })
    }

    async fn expire(&self, cx: &Ctx, cutoffs: &Cutoffs) -> Result<ExpireReport, CrmError> {
        system_only(cx)?;
        let cutoff = cutoffs.persons_last_seen_before;
        let review_candidates = in_tx(&self.service.deps.db.clone(), cx, move |tx| {
            Box::pin(async move {
                let rows: Vec<String> = sqlx::query_scalar(
                    "SELECT 'P-' || p.number FROM crm.person p \
                     WHERE p.status = 'active' AND p.deleted_at IS NULL AND p.last_seen_at < $1 \
                       AND NOT EXISTS (SELECT 1 FROM crm.affiliation a JOIN crm.deal d \
                            ON d.company_id = a.company_id AND d.deleted_at IS NULL \
                            WHERE a.person_id = p.id) \
                       AND NOT EXISTS (SELECT 1 FROM crm.affiliation a JOIN crm.company c \
                            ON c.id = a.company_id WHERE a.person_id = p.id AND c.relationship = 'customer') \
                     ORDER BY p.number",
                )
                .bind(cutoff)
                .fetch_all(&mut **tx)
                .await?;
                Ok(rows)
            })
        })
        .await?;
        Ok(ExpireReport { review_candidates })
    }

    async fn purge_person_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<u64, CrmError> {
        system_only(cx)?;
        self.service.purge_person_trash(cx, before, held).await
    }

    async fn purge_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<wrapt_crm_api::TrashPurged, CrmError> {
        system_only(cx)?;
        self.service.purge_trash(cx, before, held).await
    }
}
