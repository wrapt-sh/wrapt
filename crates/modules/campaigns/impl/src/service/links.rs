//! Tracked links and the UTM builder (plan amendment A2): `utm_content` is the link's code and
//! never an input; the destination must pass the host allow-list; pre-existing `utm_*` parameters
//! are replaced and other query parameters kept.

use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignsError, LinkArchivedV1, LinkCreatedV1, NewLinkResult, NewTrackedLink, TrackedLink,
    UtmRequest, UtmResult,
};
use wrapt_core::Ctx;
use wrapt_db::Tx;

use super::write::agent_direct;
use super::{Failure, Service, in_tx, invalid, is_agent, require_row};
use crate::LINK_HOSTS;
use crate::events::facets;
use crate::repo::{self, CampaignRow, LinkRow};
use crate::utm::{self, UtmError};

const CODE_TRIES: usize = 8;
const MAX_FIELD: usize = 100;

/// The field error of a refused destination or parameter.
pub(crate) fn utm_error(
    e: UtmError,
    destination: &str,
    params: [(&'static str, &str); 2],
) -> CampaignsError {
    match e {
        UtmError::Url => invalid(destination, "Use an http or https address."),
        UtmError::NotHttps => invalid(
            destination,
            "Use an https address while no host allow-list is set.",
        ),
        UtmError::Host => invalid(destination, "The host is not on the allow-list."),
        UtmError::Param(name) => {
            let pointer = params
                .iter()
                .find(|(n, _)| *n == name)
                .map_or_else(|| "/".to_owned(), |(_, p)| (*p).to_owned());
            invalid(&pointer, "The value must not be empty.")
        }
    }
}

fn optional(v: Option<&str>, pointer: &str) -> Result<String, CampaignsError> {
    match v.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if v.chars().count() > MAX_FIELD => {
            Err(invalid(pointer, "At most 100 characters."))
        }
        Some(v) => Ok(v.to_owned()),
        None => Ok(String::new()),
    }
}

/// A link input checked and ready to store, with the address it builds.
#[derive(Debug, Clone)]
pub(crate) struct PreparedLink {
    pub(crate) input: NewTrackedLink,
    pub(crate) channel: String,
    pub(crate) placement: String,
    pub(crate) partner_ref: Option<String>,
    pub(crate) warnings: Vec<String>,
}

pub(crate) fn link_view(l: &LinkRow) -> Result<TrackedLink, CampaignsError> {
    let url = utm::compose(
        &l.destination_url,
        &l.utm_campaign,
        &l.utm_source,
        &l.utm_medium,
        Some(&l.utm_content),
        l.utm_term.as_deref(),
    )
    .map_or_else(|_| l.destination_url.clone(), |b| b.url);
    Ok(TrackedLink {
        code: l.code.clone(),
        destination_url: l.destination_url.clone(),
        utm_source: l.utm_source.clone(),
        utm_medium: l.utm_medium.clone(),
        utm_campaign: l.utm_campaign.clone(),
        utm_content: l.utm_content.clone(),
        utm_term: l.utm_term.clone(),
        channel: l.channel.clone(),
        placement: l.placement.clone(),
        partner_ref: l.partner_ref.clone(),
        archived: l.archived_at.is_some(),
        url,
        created_at: l.created_at,
    })
}

impl Service {
    /// Checks a link input before any row is touched.
    pub(crate) fn prep_link(&self, input: &NewTrackedLink) -> Result<PreparedLink, CampaignsError> {
        let hosts = self.deps.settings.get(&LINK_HOSTS);
        let warnings =
            utm::check_destination(input.destination_url.trim(), &hosts).map_err(|e| {
                utm_error(
                    e,
                    "/destination_url",
                    [("utm_source", "/utm_source"), ("utm_medium", "/utm_medium")],
                )
            })?;
        for (value, name, pointer) in [
            (&input.utm_source, "utm_source", "/utm_source"),
            (&input.utm_medium, "utm_medium", "/utm_medium"),
        ] {
            utm::clean(value, name)
                .map_err(|_| invalid(pointer, "The value must not be empty."))?;
        }
        if let Some(t) = input.utm_term.as_deref().filter(|t| !t.trim().is_empty()) {
            utm::clean(t, "utm_term")
                .map_err(|_| invalid("/utm_term", "The value is too long."))?;
        }
        if let Some(code) = &input.code
            && !utm::valid_code(code)
        {
            return Err(invalid(
                "/code",
                "A code is 3 to 64 characters of a-z, 0-9, hyphens and underscores.",
            ));
        }
        Ok(PreparedLink {
            channel: optional(input.channel.as_deref(), "/channel")?,
            placement: optional(input.placement.as_deref(), "/placement")?,
            partner_ref: match input
                .partner_ref
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                Some(p) if p.chars().count() > MAX_FIELD => {
                    return Err(invalid("/partner_ref", "At most 100 characters."));
                }
                Some(p) => Some(p.to_owned()),
                None => None,
            },
            input: input.clone(),
            warnings,
        })
    }

    /// Inserts a prepared link of `row`: the given code when free, else a generated one, retried
    /// on a collision. Emits `campaigns.link.created`.
    pub(crate) async fn insert_prepared_link(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &CampaignRow,
        p: &PreparedLink,
    ) -> Result<LinkRow, Failure> {
        let by = cx.actor().user_id().as_uuid();
        let mut attempts = 0;
        let stored = loop {
            let given = p.input.code.is_some();
            let code = p
                .input
                .code
                .clone()
                .unwrap_or_else(|| self.deps.codes.next());
            let link = LinkRow {
                code: code.clone(),
                destination_url: p.input.destination_url.trim().to_owned(),
                utm_source: utm::clean(&p.input.utm_source, "utm_source")
                    .map_err(|_| invalid("/utm_source", "The value must not be empty."))?,
                utm_medium: utm::clean(&p.input.utm_medium, "utm_medium")
                    .map_err(|_| invalid("/utm_medium", "The value must not be empty."))?,
                utm_campaign: row.slug.clone(),
                utm_content: code,
                utm_term: p
                    .input
                    .utm_term
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .map(|t| utm::clean(t, "utm_term"))
                    .transpose()
                    .map_err(|_| invalid("/utm_term", "The value is too long."))?,
                channel: p.channel.clone(),
                placement: p.placement.clone(),
                partner_ref: p.partner_ref.clone(),
                archived_at: None,
                created_at: cx.now(),
            };
            if repo::insert_link(tx, row.id, &link, by).await? {
                break link;
            }
            if given {
                return Err(CampaignsError::LinkCodeTaken.into());
            }
            attempts += 1;
            if attempts >= CODE_TRIES {
                return Err(CampaignsError::Conflict.into());
            }
        };
        self.emit(
            tx,
            "campaigns.link.created",
            row,
            &LinkCreatedV1 {
                code: stored.code.clone(),
                channel: stored.channel.clone(),
            },
            facets(&row.status, &row.kind),
        )
        .await?;
        Ok(stored)
    }

    pub(crate) async fn add_link_in(
        &self,
        cx: &Ctx,
        key: &str,
        link: NewTrackedLink,
    ) -> Result<NewLinkResult, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let prepared = self.prep_link(&link)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let p = prepared.clone();
        let stored = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, p) = (s.clone(), caller.clone(), key.clone(), p.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                s.insert_prepared_link(tx, &cx, &row, &p).await
            })
        })
        .await?;
        Ok(NewLinkResult {
            link: link_view(&stored)?,
            warnings: prepared.warnings,
        })
    }

    /// Up to 20 links of one call, created in one transaction (the agent tool `create_link`).
    pub(crate) async fn add_links_in(
        &self,
        cx: &Ctx,
        key: &str,
        links: Vec<NewTrackedLink>,
    ) -> Result<Vec<NewLinkResult>, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let prepared = links
            .iter()
            .map(|l| self.prep_link(l))
            .collect::<Result<Vec<_>, _>>()?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let stored = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, prepared) = (s.clone(), caller.clone(), key.clone(), prepared.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let mut out = Vec::new();
                for p in &prepared {
                    let stored = s.insert_prepared_link(tx, &cx, &row, p).await?;
                    out.push(NewLinkResult {
                        link: link_view(&stored)?,
                        warnings: p.warnings.clone(),
                    });
                }
                s.record_effect(tx, &cx, || crate::agent::links_value(&key, &out))
                    .await?;
                Ok(out)
            })
        })
        .await?;
        Ok(stored)
    }

    pub(crate) async fn archive_link_in(
        &self,
        cx: &Ctx,
        key: &str,
        code: &str,
    ) -> Result<TrackedLink, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let (s, caller, key, code) = (self.clone(), cx.clone(), key.to_owned(), code.to_owned());
        let stored = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, code) = (s.clone(), caller.clone(), key.clone(), code.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let mut link = repo::link(tx, row.id, &code, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                if link.archived_at.is_none() {
                    repo::archive_link(tx, row.id, &code, cx.now()).await?;
                    link.archived_at = Some(cx.now());
                    s.emit(
                        tx,
                        "campaigns.link.archived",
                        &row,
                        &LinkArchivedV1 { code },
                        facets(&row.status, &row.kind),
                    )
                    .await?;
                }
                Ok(link)
            })
        })
        .await?;
        Ok(link_view(&stored)?)
    }

    pub(crate) async fn links_in(&self, cx: &Ctx, key: &str) -> Result<Vec<TrackedLink>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, wrapt_authz::Action::Read, &row.guard())?;
        let rows = repo::links(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(rows
            .iter()
            .map(link_view)
            .collect::<Result<Vec<_>, CampaignsError>>()?)
    }

    pub(crate) fn utm_in(&self, cx: &Ctx, r: &UtmRequest) -> Result<UtmResult, CampaignsError> {
        self.module_access(cx, Action::Read)?;
        let hosts = self.deps.settings.get(&LINK_HOSTS);
        let slug = r
            .slug
            .as_deref()
            .ok_or_else(|| invalid("/slug", "The campaign slug is required."))?;
        let built = utm::build(
            r.destination_url.trim(),
            &hosts,
            slug,
            &r.source,
            &r.medium,
            r.content.as_deref(),
            r.term.as_deref(),
        )
        .map_err(|e| {
            utm_error(
                e,
                "/destination_url",
                [("utm_source", "/source"), ("utm_medium", "/medium")],
            )
        })?;
        Ok(UtmResult {
            url: built.url,
            params: built.params,
            warnings: built.warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_param_error_points_at_the_input_that_caused_it() {
        let e = utm_error(
            UtmError::Param("utm_medium"),
            "/destination_url",
            [("utm_source", "/source"), ("utm_medium", "/medium")],
        );
        let CampaignsError::Invalid(errors) = e else {
            panic!("{e:?}")
        };
        assert_eq!(errors[0].pointer, "/medium");
    }
}
