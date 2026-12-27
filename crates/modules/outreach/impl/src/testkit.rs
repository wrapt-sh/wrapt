//! Seams for the integration tests. Not part of the module's API.

use serde_json::Value;
use uuid::Uuid;
use wrapt_db::Tx;

use crate::apply::ledger;

/// The apply ledger of `outreach.apply_ledger`, as the apply handler uses it.
pub mod apply_ledger {
    use super::{Tx, Uuid, Value, ledger};

    /// Inserts the row if absent, locks it and returns `(fenced_through, result)`.
    ///
    /// # Errors
    /// The database's.
    pub async fn lock(
        tx: &mut Tx,
        id: Uuid,
        op: &str,
    ) -> Result<(i64, Option<Value>), sqlx::Error> {
        ledger::lock(tx, id, op).await
    }

    /// Records the result with the change.
    ///
    /// # Errors
    /// The database's.
    pub async fn record(tx: &mut Tx, id: Uuid, op: &str, value: &Value) -> Result<(), sqlx::Error> {
        ledger::record(tx, id, op, value).await
    }

    /// Raises the fence through `through`; never lowers it.
    ///
    /// # Errors
    /// The database's.
    pub async fn fence(tx: &mut Tx, id: Uuid, op: &str, through: i64) -> Result<(), sqlx::Error> {
        ledger::fence(tx, id, op, through).await
    }

    /// The recorded result, if the change was made.
    ///
    /// # Errors
    /// The database's.
    pub async fn recorded(tx: &mut Tx, id: Uuid, op: &str) -> Result<Option<Value>, sqlx::Error> {
        ledger::recorded(tx, id, op).await
    }
}

/// The pure checks of a send request.
pub mod validate {
    use uuid::Uuid;
    use wrapt_core::FieldError;
    use wrapt_outreach_api::{OutreachSendBody, SourceRef};

    use crate::service::validate as v;

    /// Every field problem of `body`.
    #[must_use]
    pub fn check(body: &OutreachSendBody) -> Vec<FieldError> {
        v::check(body)
    }

    /// Whether a source reference has the shape of its kind.
    #[must_use]
    pub fn source_shape_ok(source: &SourceRef) -> bool {
        v::source_shape_ok(source)
    }

    /// The SHA-256 of the semantic fields.
    #[must_use]
    pub fn fingerprint(body: &OutreachSendBody) -> String {
        v::fingerprint(body)
    }

    /// The server-derived send key.
    #[must_use]
    pub fn server_key(sender: Uuid, header_key: &str) -> String {
        v::server_key(sender, header_key)
    }

    /// The distinct recipient domains.
    #[must_use]
    pub fn domains(to: &[String], cc: &[String]) -> Vec<String> {
        v::domains(to, cc)
    }
}

/// Whether `cx` may send mail: only a signed-in person's own session.
#[must_use]
pub fn may_send(cx: &wrapt_core::Ctx) -> bool {
    crate::service::Service::person(cx).is_ok()
}

/// Open drafts, as the draft tool (a later task of the lane) will file them, for the apply tests.
pub mod drafts {
    use uuid::Uuid;
    use wrapt_authz::Visibility;
    use wrapt_core::Ctx;
    use wrapt_db::{Db, Tx};
    use wrapt_graph::{Acl, Graph, NewEntity};
    use wrapt_outreach_api::PREFIX;

    use crate::SCHEMA;

    /// What a seeded draft says.
    #[derive(Debug, Clone)]
    pub struct Seed<'a> {
        /// The person it is for.
        pub on_behalf_of: Uuid,
        /// Recipients.
        pub to: &'a [&'a str],
        /// The subject.
        pub subject: &'a str,
        /// The body.
        pub body: &'a str,
        /// Other people who may read the draft (the draft's ACL principals besides its owner).
        pub readers: &'a [Uuid],
    }

    /// Inserts an open (`proposed`) draft and its graph entity; returns its id and `MD-n` key.
    ///
    /// # Errors
    /// The database's or the graph's, as text.
    pub async fn seed(
        db: &Db,
        graph: &Graph,
        cx: &Ctx,
        d: &Seed<'_>,
    ) -> Result<(Uuid, String), String> {
        let id = Uuid::now_v7();
        // fence-ok: a test seam
        let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
        let key = graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: d.subject.to_owned(),
                    chip_state: Some("proposed".to_owned()),
                    acl: Acl {
                        visibility: Visibility::Restricted,
                        principals: std::iter::once(d.on_behalf_of)
                            .chain(d.readers.iter().copied())
                            .collect(),
                        data_class: None,
                    },
                },
            )
            .await
            .map_err(|e| e.to_string())?;
        let to: Vec<String> = d.to.iter().map(|a| (*a).to_owned()).collect();
        let number = i64::try_from(key.number()).map_err(|e| e.to_string())?;
        let at = cx.now();
        sqlx::query(
            "INSERT INTO outreach.draft (id, number, on_behalf_of_user_id, created_by, \
             acl_principals, status, to_addrs, subject, body_md, submit_key, request_fingerprint, \
             created_at, updated_at, project_id) \
             VALUES ($1, $2, $3, $3, $9, 'proposed', $4, $5, $6, $7, 'fp', $8, $8, $10)",
        )
        .bind(id)
        .bind(number)
        .bind(d.on_behalf_of)
        .bind(&to)
        .bind(d.subject)
        .bind(d.body)
        .bind(format!("draft:{}:{id}", d.on_behalf_of))
        .bind(at)
        .bind(
            std::iter::once(d.on_behalf_of)
                .chain(d.readers.iter().copied())
                .collect::<Vec<_>>(),
        )
        .bind(wrapt_projects_api::DEFAULT_PROJECT_ID)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok((id, key.to_string()))
    }

    /// Records the proposal a draft was filed as.
    ///
    /// # Errors
    /// The database's, as text.
    pub async fn set_proposal(db: &Db, cx: &Ctx, id: Uuid, key: &str) -> Result<(), String> {
        // fence-ok: a test seam
        let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
        sqlx::query("UPDATE outreach.draft SET proposal_ref = $2 WHERE id = $1")
            .bind(id)
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())
    }
}

/// One pass of the `outreach.sweep` job's recovery work; returns how many rows it settled.
///
/// # Errors
/// The service's error, as text.
pub async fn sweep(deps: crate::OutreachDeps) -> Result<u32, String> {
    crate::service::Service::new(deps)
        .sweep()
        .await
        .map_err(|e| e.to_string())
}

/// The service working in the project `selector` names, as a request with `?project=` does.
#[must_use]
pub fn service_in_project(
    deps: crate::OutreachDeps,
    selector: Option<&str>,
) -> std::sync::Arc<dyn wrapt_outreach_api::OutreachService> {
    std::sync::Arc::new(crate::service::Service::new(deps).in_project(selector.map(str::to_owned)))
}

/// Sets the purge fence as the plugin purge does: waits for every in-flight send to be recorded,
/// then sets it.
///
/// # Errors
/// The service's error, as text.
pub async fn set_purge_fence(db: &wrapt_db::Db, cx: &wrapt_core::Ctx) -> Result<(), String> {
    crate::fence::set(db, cx).await.map_err(|e| e.to_string())
}
