//! Company resolution of facts (CC5 D3): by id, by domain, or through a linked product account.
//! A deleted company does not resolve; a merged one resolves to its survivor (CC6 D5a: a fact
//! delivered after a merge lands on the survivor); a hidden one resolves (it gets items, never
//! signals).

use sqlx::Row;
use uuid::Uuid;
use wrapt_crm_api::{AccountRef, CompanyKey};
use wrapt_db::Tx;

use crate::matching::normalize::normalize_domain;
use crate::service::{Failure, Service};

/// A company a fact resolved to.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    pub(crate) id: Uuid,
    /// The key, `C-n`.
    pub(crate) key: String,
    /// `status = hidden`: items only (CRM-FR-10).
    pub(crate) hidden: bool,
}

fn resolved(row: &sqlx::postgres::PgRow) -> Result<Resolved, sqlx::Error> {
    let number: i64 = row.try_get("number")?;
    let status: String = row.try_get("status")?;
    Ok(Resolved {
        id: row.try_get("id")?,
        key: format!("C-{number}"),
        hidden: status == "hidden",
    })
}

impl Service {
    /// The live company a key names, if any.
    pub(super) async fn resolve(
        &self,
        tx: &mut Tx,
        key: &CompanyKey,
    ) -> Result<Option<Resolved>, Failure> {
        let row = match key {
            CompanyKey::Company(id) => {
                sqlx::query(
                    "SELECT id, number, status FROM crm.company \
                     WHERE id = $1 AND deleted_at IS NULL AND origin <> 'directory'",
                )
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?
            }
            CompanyKey::Domain(domain) => {
                let Ok(domain) = normalize_domain(domain) else {
                    return Ok(None);
                };
                let mut q = sqlx::QueryBuilder::new(
                    "SELECT c.id, c.number, c.status FROM crm.company_domain d \
                     JOIN crm.company c ON c.id = d.company_id \
                     WHERE d.domain = ",
                );
                q.push_bind(domain)
                    .push(" AND c.deleted_at IS NULL AND c.origin <> 'directory' AND ");
                crate::repo::push_in_project(&mut q, "c.project_id", self.lookup_project());
                q.build().fetch_optional(&mut **tx).await?
            }
            CompanyKey::Account(account) => return self.linked_company(tx, account).await,
        };
        self.canonical(tx, row.as_ref()).await
    }

    /// The surviving company of a resolved row: a merged row is followed to its survivor, which
    /// is read `FOR KEY SHARE` so a running merge is waited for (CC6 D5a).
    async fn canonical(
        &self,
        tx: &mut Tx,
        row: Option<&sqlx::postgres::PgRow>,
    ) -> Result<Option<Resolved>, Failure> {
        let Some(row) = row else { return Ok(None) };
        let id: Uuid = row.try_get("id")?;
        let survivor = crate::repo::canonical_company(tx, id).await?;
        let row = sqlx::query(
            "SELECT id, number, status FROM crm.company \
             WHERE id = $1 AND deleted_at IS NULL AND status <> 'merged' AND origin <> 'directory'",
        )
        .bind(survivor)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.as_ref().map(resolved).transpose()?)
    }

    /// The company a product account is linked to.
    pub(super) async fn linked_company(
        &self,
        tx: &mut Tx,
        account: &AccountRef,
    ) -> Result<Option<Resolved>, Failure> {
        let row = sqlx::query(
            "SELECT c.id, c.number, c.status FROM crm.company_account a \
             JOIN crm.company c ON c.id = a.company_id \
             WHERE a.namespace = $1 AND a.account_id = $2 AND a.status = 'linked' \
               AND c.deleted_at IS NULL AND c.origin <> 'directory'",
        )
        .bind(&account.namespace)
        .bind(&account.account_id)
        .fetch_optional(&mut **tx)
        .await?;
        self.canonical(tx, row.as_ref()).await
    }
}
