//! Company names by key in one statement (`CrmService::company_names`, PF-14): the batch variant
//! of `company`, under the same visibility.

use std::collections::{HashMap, HashSet};

use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{COMPANY, CompanyBrief, MAX_COMPANY_BRIEFS};

use super::{Failure, Service, invalid};
use crate::repo::{self, Which};

impl Service {
    /// The names of the readable companies among `keys`, in the order of the first key naming
    /// each; a merged key is answered by its survivor (with `redirected_from` set) in the same
    /// statement.
    pub(crate) async fn company_names_in(
        &self,
        cx: &Ctx,
        keys: &[String],
    ) -> Result<Vec<CompanyBrief>, Failure> {
        if keys.len() > MAX_COMPANY_BRIEFS {
            return Err(invalid("/keys", "At most 500 companies per call.").into());
        }
        // The kill switch first. There is no row-free module check here: `company` authorizes the
        // row (module scope, resource limit, visibility, data class), and the same predicate
        // filters the rows below, so a limited grant sees exactly its companies.
        self.enabled(cx)?;
        let mut numbers: Vec<i64> = Vec::new();
        let mut ids: Vec<Uuid> = Vec::new();
        let asked: Vec<Option<Which>> = keys
            .iter()
            .map(|key| repo::parse_key(COMPANY, key))
            .collect();
        for which in asked.iter().flatten() {
            match which {
                Which::Number(n) => numbers.push(*n),
                Which::Id(id) => ids.push(*id),
            }
        }
        if numbers.is_empty() && ids.is_empty() {
            return Ok(Vec::new());
        }
        // `a` is the asked company, `c` the one that answers: `a` itself, or its survivor when
        // `a` is merged. Both must be readable, as `company` reads both.
        let mut q = QueryBuilder::new(
            "SELECT a.id AS asked_id, a.number AS asked_number, c.id, c.number, c.name \
             FROM crm.company a \
             JOIN crm.company c ON c.id = CASE WHEN a.status = 'merged' THEN a.merged_into_id \
                                               ELSE a.id END \
             WHERE (a.number = ANY(",
        );
        q.push_bind(numbers)
            .push(") OR a.id = ANY(")
            .push_bind(ids)
            .push(")) AND a.deleted_at IS NULL AND c.deleted_at IS NULL AND (");
        repo::visible(&mut q, cx.principal(), "a")?;
        q.push(") AND (");
        repo::visible(&mut q, cx.principal(), "c")?;
        q.push(")");
        let mut tx = self.begin(cx).await?;
        let rows = q.build().fetch_all(&mut *tx).await?;
        tx.rollback().await?;

        // One brief per asked company: a merged one carries the survivor's name and key and the
        // key that was asked for, so a caller still holding the merged key finds its name.
        let mut by_number: HashMap<i64, (Uuid, CompanyBrief)> = HashMap::new();
        let mut by_id: HashMap<Uuid, (Uuid, CompanyBrief)> = HashMap::new();
        for row in &rows {
            let number: i64 = row.try_get("number")?;
            let asked_id: Uuid = row.try_get("asked_id")?;
            let asked_number: i64 = row.try_get("asked_number")?;
            let id: Uuid = row.try_get("id")?;
            let brief = CompanyBrief {
                id,
                key: format!("{}-{number}", COMPANY.as_str()),
                name: row.try_get("name")?,
                stage: None,
                relationship: None,
                redirected_from: (asked_id != id)
                    .then(|| format!("{}-{asked_number}", COMPANY.as_str())),
            };
            by_number.insert(asked_number, (asked_id, brief.clone()));
            by_id.insert(asked_id, (asked_id, brief));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(rows.len());
        for which in asked.into_iter().flatten() {
            let found = match which {
                Which::Number(n) => by_number.get(&n),
                Which::Id(id) => by_id.get(&id),
            };
            if let Some((asked_id, brief)) = found
                && seen.insert(*asked_id)
            {
                out.push(brief.clone());
            }
        }
        Ok(out)
    }
}
