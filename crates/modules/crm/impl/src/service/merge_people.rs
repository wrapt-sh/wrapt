//! Person merge (CC6 C1, D1 to D5, D7, D8): the same preconditions, lock discipline, field
//! choices with provenance, merge record and redirects as the company merge, over the person's
//! emails, affiliations, timeline items and matching keys. The loser keeps no personal data.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::{Ctx, Version, principal::Principal};
use wrapt_crm_api::{
    CrmError, CustomFieldDefinition, EntityRef, FieldEntity, MergeBlocked, MergeFieldDiff,
    MergeMoves, MergePerson, MergePreview, MergeSide, MergedPersonRef, PERSON, Person,
    PersonMergedV1,
};
use wrapt_db::Tx;
use wrapt_directory_api::EntityKind;
use wrapt_graph::EntityMetaPatch;

use super::merge::{
    Blocked, FieldPlan, Moved, Via, copy_field_source, count_rows, insert_record, is_empty_value,
    json_pointer, retryable, rewrite_match_keys, same_set,
};
use super::unmerge::{Kind, Recorder};
use super::{
    Failure, Service, acl_snapshot, custom, in_tx, invalid, next_version, unavailable, view,
};
use crate::directory::mirror;
use crate::{
    pii,
    repo::{self, CompanyRow, PersonRow, Which},
};

/// The core fields a person merge can choose per field; custom values are `custom.<key>`.
const CORE_FIELDS: [&str; 4] = ["full_name", "phone", "linkedin_url", "title"];

/// The two person rows of a merge, read and locked, and whether the merge is refused.
struct Planned {
    loser: PersonRow,
    survivor: PersonRow,
    blocked: Option<Blocked>,
}

fn person_value(row: &PersonRow, key: &str) -> Value {
    match key {
        "full_name" => json!(row.full_name),
        "phone" => json!(row.phone),
        "linkedin_url" => json!(row.linkedin_url),
        "title" => json!(row.title),
        other => other
            .strip_prefix("custom.")
            .and_then(|k| row.custom.get(k))
            .cloned()
            .unwrap_or(Value::Null),
    }
}

fn field_keys(a: &PersonRow, b: &PersonRow) -> Vec<String> {
    let mut keys: Vec<String> = CORE_FIELDS.iter().map(|k| (*k).to_owned()).collect();
    let custom: BTreeSet<&String> = a
        .custom
        .as_object()
        .into_iter()
        .chain(b.custom.as_object())
        .flat_map(Map::keys)
        .collect();
    keys.extend(custom.into_iter().map(|k| format!("custom.{k}")));
    keys
}

fn label_of(key: &str, defs: &[CustomFieldDefinition]) -> String {
    match key {
        "full_name" => "Name".into(),
        "phone" => "Phone".into(),
        "linkedin_url" => "LinkedIn".into(),
        "title" => "Title".into(),
        other => {
            let bare = other.strip_prefix("custom.").unwrap_or(other);
            defs.iter()
                .find(|d| d.key == bare)
                .map_or_else(|| bare.to_owned(), |d| d.label.clone())
        }
    }
}

fn plan_fields(
    loser: &PersonRow,
    survivor: &PersonRow,
    defs: &[CustomFieldDefinition],
) -> Vec<FieldPlan> {
    field_keys(loser, survivor)
        .into_iter()
        .filter_map(|key| {
            let (l, s) = (person_value(loser, &key), person_value(survivor, &key));
            if l == s {
                return None;
            }
            // The survivor's value when non-empty, else the loser's (ADR-0082 step 2).
            let default = if is_empty_value(&s) && !is_empty_value(&l) {
                MergeSide::Loser
            } else {
                MergeSide::Survivor
            };
            Some(FieldPlan {
                label: label_of(&key, defs),
                key,
                loser: l,
                survivor: s,
                default,
            })
        })
        .collect()
}

fn set_value(row: &mut PersonRow, key: &str, value: &Value) {
    match key {
        "full_name" => row.full_name = value.as_str().map(str::to_owned),
        "phone" => row.phone = value.as_str().map(str::to_owned),
        "linkedin_url" => row.linkedin_url = value.as_str().map(str::to_owned),
        "title" => row.title = value.as_str().map(str::to_owned),
        other => {
            if let Some(k) = other.strip_prefix("custom.") {
                let mut map = row.custom.as_object().cloned().unwrap_or_default();
                if value.is_null() {
                    map.remove(k);
                } else {
                    map.insert(k.to_owned(), value.clone());
                }
                row.custom = Value::Object(map);
            }
        }
    }
}

fn entity_ref(row: &PersonRow) -> EntityRef {
    EntityRef {
        key: row.key(),
        name: row.full_name.clone().unwrap_or_else(|| row.key()),
    }
}

async fn person_id(tx: &mut Tx, which: Which) -> Result<Uuid, Failure> {
    let id: Option<Uuid> = match which {
        Which::Id(id) => {
            sqlx::query_scalar("SELECT id FROM crm.person WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
        }
        Which::Number(n) => {
            sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
                .bind(n)
                .fetch_optional(&mut **tx)
                .await?
        }
    };
    id.ok_or_else(|| Failure::Error(CrmError::NotFound))
}

/// One person the caller can read, whatever its status, deleted ones included.
async fn read_row(tx: &mut Tx, p: &Principal, id: Uuid) -> Result<PersonRow, Failure> {
    let mut q = QueryBuilder::new(format!(
        "SELECT {} FROM crm.person pe WHERE pe.id = ",
        repo::PERSON_COLUMNS
    ));
    q.push_bind(id).push(" AND ");
    repo::visible(&mut q, p, "pe")?;
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
    Ok(repo::person_of(&row)?)
}

async fn deleted(tx: &mut Tx, id: Uuid) -> Result<bool, Failure> {
    Ok(
        sqlx::query_scalar("SELECT deleted_at IS NOT NULL FROM crm.person WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// The snapshot half of one person: its row, emails, affiliations, field sources and
/// web-intake touch row (`touch`, null when it has none).
async fn person_snapshot(tx: &mut Tx, id: Uuid) -> Result<Value, Failure> {
    let snapshot: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object( \
           'person', to_jsonb(p), \
           'emails', COALESCE((SELECT jsonb_agg(to_jsonb(e) ORDER BY e.email) \
               FROM crm.person_email e WHERE e.person_id = p.id), '[]'::jsonb), \
           'affiliations', COALESCE((SELECT jsonb_agg(to_jsonb(a) ORDER BY a.company_id) \
               FROM crm.affiliation a WHERE a.person_id = p.id), '[]'::jsonb), \
           'field_sources', COALESCE((SELECT jsonb_agg(to_jsonb(f) ORDER BY f.field_key) \
               FROM crm.field_source f WHERE f.entity_id = p.id), '[]'::jsonb), \
           'touch', (SELECT to_jsonb(t) FROM crm.person_touch t WHERE t.person_id = p.id)) \
         FROM crm.person p WHERE p.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    snapshot.ok_or_else(|| Failure::Error(CrmError::NotFound))
}

impl Service {
    /// Reads and locks the two persons in id order (D3) and finds the refusal, if any.
    async fn plan_person(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        into: &str,
        lock: bool,
    ) -> Result<Planned, Failure> {
        let p = cx.principal();
        let loser_which = repo::parse_key(PERSON, key).ok_or(CrmError::NotFound)?;
        let into_which = repo::parse_key(PERSON, into)
            .ok_or_else(|| invalid("/into", "The survivor must be a person key such as P-9."))?;
        let a = person_id(tx, loser_which).await?;
        let b = person_id(tx, into_which).await?;
        if a == b {
            let row = read_row(tx, p, a).await?;
            self.require_write(cx, &row.guard()).await?;
            return Ok(Planned {
                loser: row.clone(),
                survivor: row,
                blocked: Some(Blocked {
                    code: "self",
                    message: "A person cannot be merged into themselves.",
                    merged: None,
                }),
            });
        }
        if lock {
            // D3: the strongest lock on both rows first, in id order.
            sqlx::query("SELECT id FROM crm.person WHERE id = ANY($1) ORDER BY id FOR UPDATE")
                .bind([a, b].as_slice())
                .fetch_all(&mut **tx)
                .await?;
        }
        let loser = read_row(tx, p, a).await?;
        let survivor = read_row(tx, p, b).await?;
        self.require_write(cx, &loser.guard()).await?;
        self.require_write(cx, &survivor.guard()).await?;
        // Records of two projects never merge (ADR-0112, PJ6 M4): refused before any row moves.
        if repo::project_of(loser.project_id) != repo::project_of(survivor.project_id) {
            return Err(super::cross_project().into());
        }
        let blocked = if loser.status == "merged" {
            Some(Blocked {
                code: "already_merged",
                message: "This person was already merged into another.",
                merged: Some(loser.id),
            })
        } else if survivor.status == "merged" {
            Some(Blocked {
                code: "already_merged",
                message: "The survivor was already merged into another person.",
                merged: Some(survivor.id),
            })
        } else if deleted(tx, loser.id).await? || deleted(tx, survivor.id).await? {
            Some(Blocked {
                code: "deleted",
                message: "A deleted person cannot be merged.",
                merged: None,
            })
        } else if loser.status == "erased" || survivor.status == "erased" {
            Some(Blocked {
                code: "erased",
                message: "An erased person cannot be merged.",
                merged: None,
            })
        } else if loser.visibility != survivor.visibility
            || !same_set(&loser.acl_principals, &survivor.acl_principals)
            || loser.data_class != survivor.data_class
        {
            Some(Blocked {
                code: "acl_mismatch",
                message: "The two people are visible to different people; change the visibility first.",
                merged: None,
            })
        } else {
            None
        };
        Ok(Planned {
            loser,
            survivor,
            blocked,
        })
    }

    /// The pair check of a `crm.merge` proposal (D11), as for companies.
    pub(crate) async fn check_person_pair(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<(Version, String), Failure> {
        let mut tx = self.begin(cx).await?;
        let plan = self.plan_person(&mut tx, cx, key, into, false).await?;
        if let Some(blocked) = &plan.blocked {
            let failure = self.refusal(&mut tx, "person", blocked).await;
            tx.rollback().await?;
            return Err(failure);
        }
        tx.rollback().await?;
        Ok((plan.loser.version, plan.loser.status))
    }

    pub(crate) async fn merge_preview_person_in(
        &self,
        cx: &Ctx,
        key: &str,
        into: &str,
    ) -> Result<MergePreview, Failure> {
        self.merge_admin(cx)?;
        // The preview shows the personal values of both sides.
        if !pii::can_see(cx.principal()) {
            return Err(CrmError::Forbidden.into());
        }
        let mut tx = self.begin(cx).await?;
        let plan = self.plan_person(&mut tx, cx, key, into, false).await?;
        let defs = custom::definitions(
            &mut tx,
            FieldEntity::Person,
            repo::project_of(plan.loser.project_id),
        )
        .await?;
        let fields = plan_fields(&plan.loser, &plan.survivor, &defs)
            .into_iter()
            .map(|f| MergeFieldDiff {
                key: f.key,
                label: f.label,
                loser_value: f.loser,
                survivor_value: f.survivor,
                default: f.default,
            })
            .collect();
        let moves = MergeMoves {
            emails: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.person_email WHERE person_id = $1",
                plan.loser.id,
            )
            .await?,
            affiliations: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.affiliation WHERE person_id = $1",
                plan.loser.id,
            )
            .await?,
            timeline_items: count_rows(
                &mut tx,
                "SELECT count(*) FROM crm.timeline_item WHERE person_id = $1",
                plan.loser.id,
            )
            .await?,
            ..MergeMoves::default()
        };
        let blocked = plan.blocked.as_ref().map(|b| MergeBlocked {
            code: b.code.to_owned(),
            message: b.message.to_owned(),
        });
        tx.rollback().await?;
        Ok(MergePreview {
            from: entity_ref(&plan.loser),
            into: entity_ref(&plan.survivor),
            fields,
            deal_conflicts: Vec::new(),
            moves,
            blocked,
        })
    }

    pub(crate) async fn merge_person_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: MergePerson,
        expected: Option<Version>,
    ) -> Result<Person, Failure> {
        self.merge_admin(cx)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let outcome = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, input) = (s.clone(), caller.clone(), key.clone(), input.clone());
            Box::pin(async move { s.merge_person_tx(tx, &cx, &key, &input, expected).await })
        })
        .await;
        retryable(outcome)
    }

    pub(crate) async fn merge_person_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: &MergePerson,
        expected: Option<Version>,
    ) -> Result<Person, Failure> {
        // A merge moves emails and replaces phone and LinkedIn values: the same write restriction
        // as a personal field edit applies, in the path both the REST call and the approval take.
        if !pii::can_see(cx.principal()) {
            return Err(CrmError::Forbidden.into());
        }
        sqlx::query("SET LOCAL statement_timeout = '60s'")
            .execute(&mut **tx)
            .await?;
        super::merge::lock_merge_shared(tx).await?;
        let plan = self.plan_person(tx, cx, key, &input.into, true).await?;
        if let Some(blocked) = &plan.blocked {
            return Err(self.refusal(tx, "person", blocked).await);
        }
        let (loser, survivor) = (plan.loser, plan.survivor);
        if expected.is_some() {
            let current = view::person(tx, cx.principal(), &loser).await?;
            Service::stale(expected, loser.version, loser.id, &current)?;
        }
        let survivor = self
            .merge_person_body(
                tx,
                cx,
                loser,
                survivor,
                input,
                Via::Endpoint(Uuid::now_v7()),
            )
            .await?;
        view::person(tx, cx.principal(), &survivor).await
    }

    /// Everything of a person merge after its checks (see `merge_company_body`). Returns the
    /// survivor as saved.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn merge_person_body(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        loser: PersonRow,
        mut survivor: PersonRow,
        input: &MergePerson,
        via: Via,
    ) -> Result<PersonRow, Failure> {
        let record = via.record();
        if matches!(via, Via::Endpoint(_)) {
            // The Directory must hold both rows before it merges them.
            mirror::mirror_person_row(tx, self.dir(), loser.id).await?;
            mirror::mirror_person_row(tx, self.dir(), survivor.id).await?;
        }
        let now = cx.now();
        let actor_id = cx.actor().user_id().as_uuid();
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let (loser_key, survivor_key) = (loser.key(), survivor.key());

        let defs = custom::definitions(tx, FieldEntity::Person, repo::project_of(loser.project_id))
            .await?;
        let wanted = input.fields.clone().unwrap_or_default();
        let known = field_keys(&loser, &survivor);
        for k in wanted.keys() {
            if !known.contains(k) {
                return Err(
                    invalid(&json_pointer(k), "This field cannot be chosen in a merge.").into(),
                );
            }
        }
        let fields = plan_fields(&loser, &survivor, &defs);

        // D8: the snapshot is taken before anything changes.
        let snapshot = json!({
            "from": person_snapshot(tx, loser.id).await?,
            "into": person_snapshot(tx, survivor.id).await?,
        });
        let mut moved = Moved::default();
        // What undoing the merge needs: the rows of both people before any change.
        let recorder = Recorder::start(tx, Kind::Person, loser.id, survivor.id).await?;

        // The companies whose contact list changes: their lists before the moves.
        let affected: Vec<Uuid> = sqlx::query_scalar(
            "SELECT company_id FROM crm.affiliation WHERE person_id = $1 ORDER BY company_id",
        )
        .bind(loser.id)
        .fetch_all(&mut **tx)
        .await?;
        let mut contacts_before: BTreeMap<Uuid, Vec<String>> = BTreeMap::new();
        for id in &affected {
            contacts_before.insert(*id, super::people::contact_keys(tx, *id).await?);
        }

        // D4: fields and provenance.
        let before = survivor.clone();
        let mut applied: BTreeMap<String, MergeSide> = BTreeMap::new();
        for f in &fields {
            let side = wanted.get(&f.key).copied().unwrap_or(f.default);
            applied.insert(f.key.clone(), side);
            if side == MergeSide::Loser {
                set_value(&mut survivor, &f.key, &f.loser);
            }
        }
        for k in &known {
            let side = applied.get(k).copied();
            copy_field_source(tx, loser.id, survivor.id, k, side == Some(MergeSide::Loser)).await?;
        }
        // Sources of the keys no field covers (the addresses): the survivor's own stay.
        let others: Vec<String> = sqlx::query_scalar(
            "SELECT field_key FROM crm.field_source WHERE entity_id = $1 ORDER BY field_key",
        )
        .bind(loser.id)
        .fetch_all(&mut **tx)
        .await?;
        for k in others.iter().filter(|k| !known.contains(k)) {
            copy_field_source(tx, loser.id, survivor.id, k, false).await?;
        }
        sqlx::query("DELETE FROM crm.field_source WHERE entity_id = $1")
            .bind(loser.id)
            .execute(&mut **tx)
            .await?;

        // D5: the moves.
        let primary: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crm.person_email WHERE person_id = $1 AND is_primary)",
        )
        .bind(survivor.id)
        .fetch_one(&mut **tx)
        .await?;
        // The Directory's choice of the loser's primary email: the survivor's flag goes when the
        // loser holds one, so the loser's stays the only primary.
        let loser_primary: bool = matches!(
            via,
            Via::Directory {
                primary_email_from_loser: true,
                ..
            }
        ) && sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM crm.person_email WHERE person_id = $1 AND is_primary)",
        )
        .bind(loser.id)
        .fetch_one(&mut **tx)
        .await?;
        if loser_primary {
            sqlx::query(
                "UPDATE crm.person_email SET is_primary = false \
                 WHERE person_id = $1 AND is_primary",
            )
            .bind(survivor.id)
            .execute(&mut **tx)
            .await?;
        } else if primary {
            sqlx::query(
                "UPDATE crm.person_email SET is_primary = false \
                 WHERE person_id = $1 AND is_primary",
            )
            .bind(loser.id)
            .execute(&mut **tx)
            .await?;
        }
        let emails: Vec<String> = sqlx::query_scalar(
            "UPDATE crm.person_email SET person_id = $2 WHERE person_id = $1 RETURNING email",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("person_email", emails);
        let works = move_affiliations(tx, loser.id, survivor.id, &mut moved).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE crm.timeline_item SET person_id = $2, \
               visibility_entity_id = CASE WHEN visibility_entity_id = $1 THEN $2 \
                                           ELSE visibility_entity_id END, \
               visibility_ref = CASE WHEN visibility_entity_id = $1 THEN $4 ELSE visibility_ref END, \
               subject_ref = CASE WHEN subject_ref = $3 THEN $4 ELSE subject_ref END, \
               payload = CASE WHEN payload->>'person' = $3 \
                              THEN payload || jsonb_build_object('person', $4::text) ELSE payload END \
             WHERE person_id = $1 RETURNING id",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(&loser_key)
        .bind(&survivor_key)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("timeline_item", ids);
        let touch = super::matching::web_intake::merge_touch(tx, loser.id, survivor.id).await?;
        moved.add("person_touch", touch);
        rewrite_match_keys(tx, self.dir(), &loser_key, &survivor_key, &mut moved).await?;
        let earlier: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE crm.person SET merged_into_id = $2 WHERE merged_into_id = $1 RETURNING id",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .fetch_all(&mut **tx)
        .await?;
        moved.add("person_merged_into", earlier.clone());

        // The loser becomes a tombstone without personal data (D8); the survivor takes the
        // chosen fields and the more recent meeting.
        let loser_version = next_version(loser.version)?;
        sqlx::query(
            "UPDATE crm.person SET status = 'merged', merged_into_id = $2, version = $3, \
             updated_at = $4, updated_by = $5, updated_via = $6, full_name = NULL, phone = NULL, \
             linkedin_url = NULL, title = NULL, custom = '{}' WHERE id = $1",
        )
        .bind(loser.id)
        .bind(survivor.id)
        .bind(loser_version)
        .bind(now)
        .bind(actor_id)
        .bind(&actor)
        .execute(&mut **tx)
        .await?;
        survivor.version = next_version(survivor.version)?;
        survivor.updated_at = now;
        survivor.updated_by = actor_id;
        survivor.updated_via = actor;
        if loser.last_seen_at > survivor.last_seen_at {
            survivor.last_seen_at = loser.last_seen_at;
        }
        let newer_meeting = loser.last_meeting_at > survivor.last_meeting_at;
        if newer_meeting {
            survivor.last_meeting_at = loser.last_meeting_at;
        }
        repo::save_person(tx, &survivor).await?;
        if newer_meeting {
            sqlx::query(
                "UPDATE crm.person s SET last_meeting_ref = l.last_meeting_ref \
                 FROM crm.person l WHERE s.id = $2 AND l.id = $1",
            )
            .bind(loser.id)
            .bind(survivor.id)
            .execute(&mut **tx)
            .await?;
        }

        // The graph: links, aliases and the redirect (ADR-0008), then the survivor's title.
        let choices = json!({"fields": wanted, "applied": applied});
        if matches!(via, Via::Endpoint(_)) {
            mirror::directory_merge(
                tx,
                self.dir(),
                EntityKind::Person,
                loser.id,
                survivor.id,
                record,
                choices.clone(),
            )
            .await?;
        }
        if survivor.full_name != before.full_name
            && let Some(title) = &survivor.full_name
        {
            self.deps
                .graph
                .update_entity(
                    tx,
                    survivor.id,
                    EntityMetaPatch {
                        title: Some(title.clone()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await?;
        }
        for (company, current) in &works {
            self.sync_works_at(tx, survivor.id, *company, *current)
                .await?;
        }
        // Companies whose contact list now names the survivor say so (person keys only).
        let system = Principal::system();
        for (id, keys) in &contacts_before {
            let company: CompanyRow =
                repo::read_company_any(tx, &system, Which::Id(*id), true, true).await?;
            self.contacts_changed(tx, cx, &company, keys).await?;
        }

        // D8 and D7.
        recorder.finish(tx, &mut moved, Vec::new()).await?;
        insert_record(
            tx,
            cx,
            record,
            "person",
            loser.id,
            survivor.id,
            &snapshot,
            &moved.into_value(),
            &choices,
        )
        .await?;
        mirror::mirror_person_after_merge(tx, self.dir(), loser.id, survivor.id, &earlier).await?;
        let payload = PersonMergedV1 {
            from: MergedPersonRef {
                id: loser.id,
                reference: loser_key,
            },
            into: MergedPersonRef {
                id: survivor.id,
                reference: survivor_key,
            },
            merge_record: record,
        };
        self.emit(
            tx,
            "crm.person.merged",
            &survivor.key(),
            survivor.id,
            survivor.version,
            &payload,
            acl_snapshot(&survivor.guard())?,
            Map::new(),
        )
        .await?;
        Ok(survivor)
    }
}

/// Moves the loser's affiliations (D5): where the survivor already works at the company its row
/// stays, takes the loser's title when it has none and the primary flag when the loser held it
/// (the company then still has exactly one primary contact); the loser's row goes. The rest are
/// re-pointed. Returns each company with whether the survivor's affiliation there is current,
/// for the `works_at` links.
async fn move_affiliations(
    tx: &mut Tx,
    loser: Uuid,
    survivor: Uuid,
    moved: &mut Moved,
) -> Result<Vec<(Uuid, bool)>, Failure> {
    let collisions = sqlx::query(
        "DELETE FROM crm.affiliation l WHERE l.person_id = $1 AND EXISTS ( \
           SELECT 1 FROM crm.affiliation s WHERE s.person_id = $2 AND s.company_id = l.company_id) \
         RETURNING l.company_id, l.title, l.is_current, l.is_primary_contact",
    )
    .bind(loser)
    .bind(survivor)
    .fetch_all(&mut **tx)
    .await?;
    let mut works: BTreeMap<Uuid, bool> = BTreeMap::new();
    for row in &collisions {
        let company: Uuid = row.try_get("company_id")?;
        let current: bool = sqlx::query_scalar(
            "UPDATE crm.affiliation SET \
               title = CASE WHEN title IS NULL OR title = '' THEN $3 ELSE title END, \
               is_current = is_current OR $4, is_primary_contact = is_primary_contact OR $5 \
             WHERE person_id = $2 AND company_id = $1 RETURNING is_current",
        )
        .bind(company)
        .bind(survivor)
        .bind(row.try_get::<Option<String>, _>("title")?)
        .bind(row.try_get::<bool, _>("is_current")?)
        .bind(row.try_get::<bool, _>("is_primary_contact")?)
        .fetch_one(&mut **tx)
        .await?;
        works.insert(company, current);
    }
    moved.add("affiliation_merged", works.keys().copied());
    let rest = sqlx::query(
        "UPDATE crm.affiliation SET person_id = $2 WHERE person_id = $1 \
         RETURNING company_id, is_current",
    )
    .bind(loser)
    .bind(survivor)
    .fetch_all(&mut **tx)
    .await?;
    let mut companies = Vec::new();
    for row in &rest {
        let company: Uuid = row.try_get("company_id")?;
        companies.push(company);
        works.insert(company, row.try_get("is_current")?);
    }
    moved.add("affiliation", companies);
    Ok(works.into_iter().collect())
}
