//! SQL of the send log (`outreach.send_request`). Fixed statements with bound values; no module
//! reads another module's tables.

use serde_json::Value;
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;

const COLUMNS: &str = "id, sender_user_id, connection_id, idempotency_key, request_fingerprint, \
     to_addrs, cc_addrs, subject, status, error_code, receipt_id, provider_message_id, \
     provider_thread_id, source_kind, source_ref, subject_refs, sender_name, sender_address, \
     created_at, sent_at, project_id";

/// A `send_request` row, without the body.
#[derive(Debug, Clone)]
pub(crate) struct SendRow {
    pub(crate) id: Uuid,
    pub(crate) sender_user_id: Uuid,
    pub(crate) connection_id: Option<Uuid>,
    pub(crate) key: String,
    pub(crate) fingerprint: String,
    pub(crate) to: Vec<String>,
    pub(crate) cc: Vec<String>,
    pub(crate) subject: String,
    pub(crate) status: String,
    pub(crate) error_code: Option<String>,
    #[allow(dead_code)]
    pub(crate) receipt_id: Option<String>,
    #[allow(dead_code)]
    pub(crate) provider_message_id: Option<String>,
    #[allow(dead_code)]
    pub(crate) provider_thread_id: Option<String>,
    pub(crate) source_kind: Option<String>,
    pub(crate) source_ref: Option<String>,
    pub(crate) subject_refs: Vec<String>,
    pub(crate) sender_name: String,
    pub(crate) sender_address: String,
    pub(crate) created_at: Timestamp,
    pub(crate) sent_at: Option<Timestamp>,
    /// The project the request belongs to (`None` before the backfill reached it).
    pub(crate) project_id: Option<Uuid>,
}

fn row_of(r: &sqlx::postgres::PgRow) -> Result<SendRow, sqlx::Error> {
    let refs: Value = r.try_get("subject_refs")?;
    Ok(SendRow {
        id: r.try_get("id")?,
        sender_user_id: r.try_get("sender_user_id")?,
        connection_id: r.try_get("connection_id")?,
        key: r.try_get("idempotency_key")?,
        fingerprint: r.try_get("request_fingerprint")?,
        to: r.try_get("to_addrs")?,
        cc: r.try_get("cc_addrs")?,
        subject: r.try_get("subject")?,
        status: r.try_get("status")?,
        error_code: r.try_get("error_code")?,
        receipt_id: r.try_get("receipt_id")?,
        provider_message_id: r.try_get("provider_message_id")?,
        provider_thread_id: r.try_get("provider_thread_id")?,
        source_kind: r.try_get("source_kind")?,
        source_ref: r.try_get("source_ref")?,
        subject_refs: refs
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        sender_name: r.try_get("sender_name")?,
        sender_address: r.try_get("sender_address")?,
        created_at: r.try_get("created_at")?,
        sent_at: r.try_get("sent_at")?,
        project_id: r.try_get("project_id")?,
    })
}

/// What a claim stores.
pub(crate) struct NewClaim<'a> {
    pub(crate) id: Uuid,
    pub(crate) sender: Uuid,
    pub(crate) connection: Uuid,
    pub(crate) key: &'a str,
    pub(crate) fingerprint: &'a str,
    pub(crate) to: &'a [String],
    pub(crate) cc: &'a [String],
    pub(crate) subject: &'a str,
    pub(crate) source_kind: Option<&'a str>,
    pub(crate) source_ref: Option<&'a str>,
    pub(crate) campaign_ref: Option<&'a str>,
    pub(crate) subject_refs: &'a [String],
    pub(crate) visibility_ref: Option<&'a str>,
    pub(crate) visibility_entity_id: Option<Uuid>,
    pub(crate) data_classes: &'a [String],
    pub(crate) sender_name: &'a str,
    pub(crate) sender_address: &'a str,
    /// The C8 proposal key (`PC-n`) that authorized the send, for a proposal send.
    pub(crate) proposal_ref: Option<&'a str>,
    /// The project of the draft or source the mail is written from.
    pub(crate) project: Uuid,
    pub(crate) at: Timestamp,
}

/// Inserts the `sending` claim; false when the key is already claimed.
pub(crate) async fn insert_claim(tx: &mut Tx, c: &NewClaim<'_>) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO outreach.send_request (id, sender_user_id, connection_id, idempotency_key, \
         request_fingerprint, to_addrs, cc_addrs, subject, status, source_kind, source_ref, \
         campaign_ref, subject_refs, visibility_ref, visibility_entity_id, data_classes, \
         sender_name, sender_address, created_at, updated_at, proposal_ref, project_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'sending', $9, $10, $11, $12, $13, $14, $15, \
         $16, $17, $18, $18, $19, $20) ON CONFLICT (idempotency_key) DO NOTHING",
    )
    .bind(c.id)
    .bind(c.sender)
    .bind(c.connection)
    .bind(c.key)
    .bind(c.fingerprint)
    .bind(c.to)
    .bind(c.cc)
    .bind(c.subject)
    .bind(c.source_kind)
    .bind(c.source_ref)
    .bind(c.campaign_ref)
    .bind(Value::from(c.subject_refs.to_vec()))
    .bind(c.visibility_ref)
    .bind(c.visibility_entity_id)
    .bind(c.data_classes)
    .bind(c.sender_name)
    .bind(c.sender_address)
    .bind(c.at)
    .bind(c.proposal_ref)
    .bind(c.project)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn by_key(tx: &mut Tx, key: &str) -> Result<Option<SendRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM outreach.send_request WHERE idempotency_key = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(row_of)
        .transpose()
}

pub(crate) async fn by_id(tx: &mut Tx, id: Uuid) -> Result<Option<SendRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM outreach.send_request WHERE id = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(row_of)
        .transpose()
}

/// `sending` to `sent`: the provider ids, no body, the time. False when the row is not `sending`.
pub(crate) async fn mark_sent(
    tx: &mut Tx,
    id: Uuid,
    receipt_id: Option<&str>,
    message_id: Option<&str>,
    thread_id: Option<&str>,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outreach.send_request SET status = 'sent', error_code = NULL, body_md = NULL, \
         receipt_id = $2, provider_message_id = $3, provider_thread_id = $4, sent_at = $5, \
         updated_at = $5 WHERE id = $1 AND status = 'sending'",
    )
    .bind(id)
    .bind(receipt_id)
    .bind(message_id)
    .bind(thread_id)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// `sending` to `failed` with `code`. False when the row is not `sending`.
pub(crate) async fn mark_failed(
    tx: &mut Tx,
    id: Uuid,
    code: &str,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outreach.send_request SET status = 'failed', error_code = $2, body_md = NULL, \
         updated_at = $3 WHERE id = $1 AND status = 'sending'",
    )
    .bind(id)
    .bind(code)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Removes a claim the provider refused before accepting anything.
pub(crate) async fn delete_claim(tx: &mut Tx, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM outreach.send_request WHERE id = $1 AND status = 'sending'")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The keyset position: the last row of the previous page.
#[derive(Debug, Clone, Copy)]
pub(crate) struct After {
    pub(crate) created_at: Timestamp,
    pub(crate) id: Uuid,
}

/// The filters of a list.
pub(crate) struct Filter<'a> {
    pub(crate) sender: Option<Uuid>,
    pub(crate) source_kind: Option<&'a str>,
    pub(crate) source_ref: Option<&'a str>,
    pub(crate) after: Option<After>,
    pub(crate) limit: i64,
    /// Only requests of these projects; `None` adds no condition.
    pub(crate) projects: Option<Vec<Uuid>>,
}

/// The extra condition of a project filter, whose ids are bound as `$n`.
fn in_projects(n: u8) -> String {
    format!(" AND project_id = ANY(${n})")
}

pub(crate) async fn list(tx: &mut Tx, f: &Filter<'_>) -> Result<Vec<SendRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {COLUMNS} FROM outreach.send_request \
         WHERE ($1::uuid IS NULL OR sender_user_id = $1) \
           AND ($2::text IS NULL OR source_kind = $2) \
           AND ($3::text IS NULL OR source_ref = $3) \
           AND ($4::timestamptz IS NULL OR (created_at, id) < ($4, $5)){} \
         ORDER BY created_at DESC, id DESC LIMIT $6",
        f.projects
            .as_ref()
            .map_or_else(String::new, |_| in_projects(7))
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(f.sender)
        .bind(f.source_kind)
        .bind(f.source_ref)
        .bind(f.after.map(|a| a.created_at))
        .bind(f.after.map(|a| a.id))
        .bind(f.limit);
    if let Some(projects) = &f.projects {
        q = q.bind(projects.clone());
    }
    let rows = q.fetch_all(&mut **tx).await?;
    rows.iter().map(row_of).collect()
}

/// Claims still `sending` that were made before `before`, oldest first.
pub(crate) async fn stale_sending(
    tx: &mut Tx,
    before: Timestamp,
    limit: i64,
) -> Result<Vec<SendRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {COLUMNS} FROM outreach.send_request WHERE status = 'sending' AND created_at < $1 \
         ORDER BY created_at LIMIT $2"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(before)
        .bind(limit)
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(row_of).collect()
}

/// What a retried claim takes over from the new attempt.
pub(crate) struct Reopen<'a> {
    pub(crate) id: Uuid,
    pub(crate) sender: Uuid,
    pub(crate) connection: Uuid,
    pub(crate) fingerprint: &'a str,
    pub(crate) to: &'a [String],
    pub(crate) cc: &'a [String],
    pub(crate) subject: &'a str,
    pub(crate) sender_name: &'a str,
    pub(crate) sender_address: &'a str,
    pub(crate) at: Timestamp,
}

/// `failed` (a certain failure, never `unknown_outcome`) back to `sending` for a new attempt of
/// the same proposal. False when the claim is not in such a state.
pub(crate) async fn reopen_claim(tx: &mut Tx, r: &Reopen<'_>) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outreach.send_request SET status = 'sending', error_code = NULL, \
         sender_user_id = $2, connection_id = $3, request_fingerprint = $4, to_addrs = $5, \
         cc_addrs = $6, subject = $7, sender_name = $8, sender_address = $9, created_at = $10, \
         updated_at = $10 \
         WHERE id = $1 AND status = 'failed' AND error_code IS DISTINCT FROM 'unknown_outcome'",
    )
    .bind(r.id)
    .bind(r.sender)
    .bind(r.connection)
    .bind(r.fingerprint)
    .bind(r.to)
    .bind(r.cc)
    .bind(r.subject)
    .bind(r.sender_name)
    .bind(r.sender_address)
    .bind(r.at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The status of a draft, `None` when there is no such draft.
pub(crate) async fn draft_status(tx: &mut Tx, id: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT status FROM outreach.draft WHERE id = $1")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

/// The draft a send request belongs to.
pub(crate) async fn draft_of_request(
    tx: &mut Tx,
    request: Uuid,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM outreach.draft WHERE send_request_id = $1")
        .bind(request)
        .fetch_optional(&mut **tx)
        .await
}

/// Links the draft to its send request and writes the effective (edited) values of the message,
/// while the draft is still open.
pub(crate) async fn draft_attach(
    tx: &mut Tx,
    id: Uuid,
    request: Uuid,
    message: &Message<'_>,
    at: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE outreach.draft SET send_request_id = $2, to_addrs = $3, cc_addrs = $4, \
         subject = $5, body_md = $6, updated_at = $7, version = version + 1 \
         WHERE id = $1 AND status IN ('pending_submit', 'proposed')",
    )
    .bind(id)
    .bind(request)
    .bind(message.to)
    .bind(message.cc)
    .bind(message.subject)
    .bind(message.body_md)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The effective values of a message.
pub(crate) struct Message<'a> {
    pub(crate) to: &'a [String],
    pub(crate) cc: &'a [String],
    pub(crate) subject: &'a str,
    pub(crate) body_md: &'a str,
}

/// Closes an open draft with `status` (`sent`, `rejected` or `expired`) and clears its body.
/// False when it was not open.
pub(crate) async fn draft_close(
    tx: &mut Tx,
    id: Uuid,
    status: &str,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outreach.draft SET status = $2, body_md = NULL, closed_at = $3, updated_at = $3, \
         version = version + 1 WHERE id = $1 \
         AND (status IN ('pending_submit', 'proposed') OR (status = 'expired' AND $2 = 'sent'))",
    )
    .bind(id)
    .bind(status)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The open draft filed as proposal `key`.
pub(crate) async fn draft_of_proposal(tx: &mut Tx, key: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM outreach.draft WHERE proposal_ref = $1")
        .bind(key)
        .fetch_optional(&mut **tx)
        .await
}

const DRAFT_COLUMNS: &str = "id, number, on_behalf_of_user_id, created_by, creator_key, \
     acl_principals, status, to_addrs, cc_addrs, subject, body_md, source_kind, source_ref, \
     campaign_ref, subject_refs, visibility_ref, visibility_entity_id, data_classes, submit_key, \
     request_fingerprint, proposal_ref, created_at, project_id";

/// A `draft` row.
#[derive(Debug, Clone)]
pub(crate) struct DraftRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) on_behalf_of: Uuid,
    #[allow(dead_code)]
    pub(crate) created_by: Option<Uuid>,
    pub(crate) creator_key: String,
    pub(crate) status: String,
    pub(crate) to: Vec<String>,
    pub(crate) cc: Vec<String>,
    pub(crate) subject: String,
    pub(crate) body_md: Option<String>,
    pub(crate) source_kind: Option<String>,
    pub(crate) source_ref: Option<String>,
    pub(crate) subject_refs: Vec<String>,
    pub(crate) submit_key: String,
    pub(crate) fingerprint: String,
    pub(crate) proposal_ref: Option<String>,
    pub(crate) created_at: Timestamp,
    /// The project the draft belongs to (`None` before the backfill reached it).
    pub(crate) project_id: Option<Uuid>,
}

impl DraftRow {
    /// The draft's `MD-n` key.
    pub(crate) fn key(&self) -> String {
        format!("{}-{}", wrapt_outreach_api::PREFIX, self.number)
    }
}

fn draft_of(r: &sqlx::postgres::PgRow) -> Result<DraftRow, sqlx::Error> {
    let refs: Value = r.try_get("subject_refs")?;
    Ok(DraftRow {
        id: r.try_get("id")?,
        number: r.try_get("number")?,
        on_behalf_of: r.try_get("on_behalf_of_user_id")?,
        created_by: r.try_get("created_by")?,
        creator_key: r.try_get("creator_key")?,
        status: r.try_get("status")?,
        to: r.try_get("to_addrs")?,
        cc: r.try_get("cc_addrs")?,
        subject: r.try_get("subject")?,
        body_md: r.try_get("body_md")?,
        source_kind: r.try_get("source_kind")?,
        source_ref: r.try_get("source_ref")?,
        subject_refs: refs
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        submit_key: r.try_get("submit_key")?,
        fingerprint: r.try_get("request_fingerprint")?,
        proposal_ref: r.try_get("proposal_ref")?,
        created_at: r.try_get("created_at")?,
        project_id: r.try_get("project_id")?,
    })
}

/// What a new draft stores.
pub(crate) struct NewDraft<'a> {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) on_behalf_of: Uuid,
    pub(crate) created_by: Uuid,
    pub(crate) creator_key: &'a str,
    pub(crate) acl_principals: &'a [Uuid],
    pub(crate) message: &'a Message<'a>,
    pub(crate) source_kind: Option<&'a str>,
    pub(crate) source_ref: Option<&'a str>,
    pub(crate) campaign_ref: Option<&'a str>,
    pub(crate) subject_refs: &'a [String],
    pub(crate) visibility_ref: Option<&'a str>,
    pub(crate) visibility_entity_id: Option<Uuid>,
    pub(crate) data_classes: &'a [String],
    pub(crate) submit_key: &'a str,
    pub(crate) fingerprint: &'a str,
    /// The project of the source the draft is written from, or the caller's.
    pub(crate) project: Uuid,
    pub(crate) at: Timestamp,
}

/// Serializes the filers of one submit key for the rest of the transaction.
pub(crate) async fn lock_submit_key(tx: &mut Tx, key: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("outreach.draft:{key}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn draft_by_submit_key(
    tx: &mut Tx,
    key: &str,
) -> Result<Option<DraftRow>, sqlx::Error> {
    let sql = format!("SELECT {DRAFT_COLUMNS} FROM outreach.draft WHERE submit_key = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(key)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(draft_of)
        .transpose()
}

pub(crate) async fn draft_by_id(tx: &mut Tx, id: Uuid) -> Result<Option<DraftRow>, sqlx::Error> {
    let sql = format!("SELECT {DRAFT_COLUMNS} FROM outreach.draft WHERE id = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(draft_of)
        .transpose()
}

pub(crate) async fn draft_by_number(
    tx: &mut Tx,
    number: i64,
) -> Result<Option<DraftRow>, sqlx::Error> {
    let sql = format!("SELECT {DRAFT_COLUMNS} FROM outreach.draft WHERE number = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(number)
        .fetch_optional(&mut **tx)
        .await?
        .as_ref()
        .map(draft_of)
        .transpose()
}

/// Inserts a `pending_submit` draft.
pub(crate) async fn draft_insert(tx: &mut Tx, d: &NewDraft<'_>) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO outreach.draft (id, number, on_behalf_of_user_id, created_by, creator_key, \
         visibility, acl_principals, status, to_addrs, cc_addrs, subject, body_md, source_kind, \
         source_ref, campaign_ref, subject_refs, visibility_ref, visibility_entity_id, \
         data_classes, submit_key, request_fingerprint, created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, $4, $5, 'restricted', $6, 'pending_submit', $7, $8, $9, $10, $11, \
         $12, $13, $14, $15, $16, $17, $18, $19, $20, $20, $21)",
    )
    .bind(d.id)
    .bind(d.number)
    .bind(d.on_behalf_of)
    .bind(d.created_by)
    .bind(d.creator_key)
    .bind(d.acl_principals)
    .bind(d.message.to)
    .bind(d.message.cc)
    .bind(d.message.subject)
    .bind(d.message.body_md)
    .bind(d.source_kind)
    .bind(d.source_ref)
    .bind(d.campaign_ref)
    .bind(Value::from(d.subject_refs.to_vec()))
    .bind(d.visibility_ref)
    .bind(d.visibility_entity_id)
    .bind(d.data_classes)
    .bind(d.submit_key)
    .bind(d.fingerprint)
    .bind(d.at)
    .bind(d.project)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The project of a draft, `None` when it has none yet or does not exist.
pub(crate) async fn draft_project(tx: &mut Tx, id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    Ok(
        sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT project_id FROM outreach.draft WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .flatten(),
    )
}

/// `pending_submit` to `proposed`, with the proposal it was filed as. False when the draft is
/// not `pending_submit` (it was already closed, or already marked).
pub(crate) async fn draft_proposed(
    tx: &mut Tx,
    id: Uuid,
    proposal: &str,
    at: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "UPDATE outreach.draft SET status = 'proposed', proposal_ref = $2, updated_at = $3, \
         version = version + 1 WHERE id = $1 AND status = 'pending_submit'",
    )
    .bind(id)
    .bind(proposal)
    .bind(at)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The filters of a draft list.
pub(crate) struct DraftFilter<'a> {
    /// The reader, matched against the draft's ACL unless `all`.
    pub(crate) reader: Uuid,
    /// An administrator reads every draft.
    pub(crate) all: bool,
    /// Only drafts filed by this source (an agent's own).
    pub(crate) creator_key: Option<&'a str>,
    pub(crate) status: Option<&'a str>,
    pub(crate) after: Option<After>,
    pub(crate) limit: i64,
    /// As [`Filter::projects`].
    pub(crate) projects: Option<Vec<Uuid>>,
}

pub(crate) async fn draft_list(
    tx: &mut Tx,
    f: &DraftFilter<'_>,
) -> Result<Vec<DraftRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {DRAFT_COLUMNS} FROM outreach.draft \
         WHERE ($1::bool OR $2::uuid = ANY(acl_principals) OR on_behalf_of_user_id = $2) \
           AND ($3::text IS NULL OR creator_key = $3) \
           AND ($4::text IS NULL OR status = $4) \
           AND ($5::timestamptz IS NULL OR (created_at, id) < ($5, $6)){} \
         ORDER BY created_at DESC, id DESC LIMIT $7",
        f.projects
            .as_ref()
            .map_or_else(String::new, |_| in_projects(8))
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(f.all)
        .bind(f.reader)
        .bind(f.creator_key)
        .bind(f.status)
        .bind(f.after.map(|a| a.created_at))
        .bind(f.after.map(|a| a.id))
        .bind(f.limit);
    if let Some(projects) = &f.projects {
        q = q.bind(projects.clone());
    }
    let rows = q.fetch_all(&mut **tx).await?;
    rows.iter().map(draft_of).collect()
}

/// Ids of drafts still `pending_submit` that were stored before `before`, oldest first.
pub(crate) async fn stale_pending(
    tx: &mut Tx,
    before: Timestamp,
    limit: i64,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM outreach.draft WHERE status = 'pending_submit' AND created_at < $1 \
         ORDER BY created_at LIMIT $2",
    )
    .bind(before)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
}
