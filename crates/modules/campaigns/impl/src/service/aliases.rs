//! Self-report aliases and the queue of answers that matched nothing (CM3a, plan decisions 5, 15
//! and 17). An alias is the normalised answer text; the queue holds normalised, e-mail-redacted
//! answers with a count and never a person. The queue needs `campaigns:write`.

use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Alias, CampaignsError, DismissAnswer, MapAnswer, NewAlias, UnmappedAnswer,
};
use wrapt_core::Ctx;

use super::write::agent_direct;
use super::{Failure, Service, in_tx, invalid, is_agent, require_row, unavailable};
use crate::lead_repo;
use crate::leads::normalize_answer;
use crate::repo;

fn answer_of(raw: &str, pointer: &str) -> Result<String, CampaignsError> {
    normalize_answer(raw).ok_or_else(|| invalid(pointer, "The answer must not be empty."))
}

impl Service {
    pub(crate) async fn aliases_in(&self, cx: &Ctx, key: &str) -> Result<Vec<Alias>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let rows = lead_repo::aliases(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.created_by).collect();
        let people = self.user_refs(ids).await?;
        rows.into_iter()
            .map(|r| {
                Ok(Alias {
                    created_by: people
                        .get(&r.created_by)
                        .cloned()
                        .ok_or_else(|| unavailable("user"))?,
                    answer: r.answer,
                    created_at: r.created_at,
                })
            })
            .collect()
    }

    pub(crate) async fn add_alias_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewAlias,
    ) -> Result<Alias, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let answer = answer_of(&input.answer, "/answer")?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        self.write_alias(cx, key, &answer).await
    }

    /// Stores the alias (idempotent for the same campaign), drops the queue row and returns it.
    async fn write_alias(&self, cx: &Ctx, key: &str, answer: &str) -> Result<Alias, Failure> {
        let (caller, k, a) = (cx.clone(), key.to_owned(), answer.to_owned());
        let s = self.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, answer) = (s.clone(), caller.clone(), k.clone(), a.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                lead_repo::lock_answer(tx, &answer).await?;
                let holders = lead_repo::alias_campaigns(tx, &answer).await?;
                if holders.iter().any(|c| *c != row.id) {
                    return Err(CampaignsError::AliasConflict.into());
                }
                let by = cx.actor().user_id().as_uuid();
                lead_repo::insert_alias(tx, row.id, &answer, by, cx.now()).await?;
                lead_repo::delete_unmapped(tx, &answer).await?;
                Ok(())
            })
        })
        .await?;
        self.aliases_in(cx, key)
            .await?
            .into_iter()
            .find(|a| a.answer == answer)
            .ok_or_else(|| unavailable("alias").into())
    }

    pub(crate) async fn remove_alias_in(
        &self,
        cx: &Ctx,
        key: &str,
        answer: &str,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let answer = normalize_answer(answer);
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, answer) = (s.clone(), caller.clone(), key.clone(), answer.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                if let Some(a) = answer {
                    lead_repo::delete_alias(tx, row.id, &a).await?;
                }
                Ok(())
            })
        })
        .await
    }

    pub(crate) async fn unmapped_in(&self, cx: &Ctx) -> Result<Vec<UnmappedAnswer>, Failure> {
        self.module_access(cx, Action::Write)?;
        // The queue is the company's (a row has no project); the request must still name a project
        // the caller reaches with the module on (ADR-0112).
        self.collection(cx).await?;
        let mut tx = self.begin_read(cx).await?;
        let rows = lead_repo::unmapped_open(&mut tx).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(rows
            .into_iter()
            .map(|r| UnmappedAnswer {
                answer: r.answer,
                count: r.count,
                first_seen: r.first_seen_at,
                last_seen: r.last_seen_at,
            })
            .collect())
    }

    pub(crate) async fn map_unmapped_in(
        &self,
        cx: &Ctx,
        input: MapAnswer,
    ) -> Result<Alias, Failure> {
        self.module_access(cx, Action::Write)?;
        let answer = answer_of(&input.answer, "/answer")?;
        repo::parse_key(&input.campaign).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        self.write_alias(cx, &input.campaign, &answer).await
    }

    pub(crate) async fn dismiss_unmapped_in(
        &self,
        cx: &Ctx,
        input: DismissAnswer,
    ) -> Result<(), Failure> {
        self.module_access(cx, Action::Write)?;
        let answer = answer_of(&input.answer, "/answer")?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let mut tx = self.begin(cx).await?;
        lead_repo::dismiss_unmapped(&mut tx, &answer).await?;
        tx.commit().await.map_err(Failure::from)?;
        Ok(())
    }
}
