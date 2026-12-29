//! The CRM as the mapping job sees it (plan DT7c D16, ADR-0075 section 2): a small seam over
//! `CrmService::resolve_company` (C4), the company by key and a company search for name-only
//! suggestions. The composition root implements it over the CRM service; the module's tests use
//! an in-memory fake ([`FakeCrm`](crate::testing::FakeCrm)).
//!
//! No call creates a CRM company (option O-4 is not approved). A paying customer can become an
//! organization of the Directory, which the CRM does not show, while an administrator has the
//! creation source on.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{CompanyResolution, MatchRule};
use wrapt_revenue_api::RevenueError;

/// A CRM company as Revenue stores it: the id, the key `C-n` and the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanyInfo {
    /// The CRM company id.
    pub id: Uuid,
    /// The key, `C-n`.
    pub key: String,
    /// The display name.
    pub name: String,
}

/// What a company directory says about the company of a product account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountCompany {
    /// The directory does not hold account links: read Revenue's own projection
    /// (`revenue.account_company`, fed by the CRM's link events). The default.
    Projection,
    /// The directory holds them and this is its answer: the company the account is linked to, or
    /// none.
    Linked(Option<CompanyInfo>),
}

/// What the mapping job asks of the CRM.
#[async_trait]
pub trait CompanyDirectory: Send + Sync {
    /// Whether the CRM answers now. `false` while the CRM plugin is not enabled (PL7 Revenue):
    /// the mapping job snoozes instead of marking every customer unmapped. The default is `true`.
    fn available(&self) -> bool {
        true
    }

    /// As [`available`](Self::available), for the caller `cx`: a directory that serves reads
    /// without the CRM (the Directory plugin, DR4) answers `true` here while `available` is
    /// `false`. The mapping job and the manual link ask this. The default is `available`.
    async fn available_for(&self, _cx: &Ctx) -> bool {
        self.available()
    }

    /// The company a product account (`namespace:account_id`) is linked to, when the directory
    /// holds the links; [`AccountCompany::Projection`] (the default) when Revenue must read its
    /// own projection.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the directory fails.
    async fn account_company(
        &self,
        _cx: &Ctx,
        _account_ref: &str,
    ) -> Result<AccountCompany, RevenueError> {
        Ok(AccountCompany::Projection)
    }

    /// C4: the company for a domain or an email. A disabled CRM answers `NoMatch`.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the CRM fails.
    async fn resolve(&self, cx: &Ctx, hint: &str) -> Result<CompanyResolution, RevenueError>;

    /// The company with this key, its survivor when it was merged; `None` when it does not exist
    /// or the caller cannot see it.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the CRM fails.
    async fn by_key(&self, cx: &Ctx, key: &str) -> Result<Option<CompanyInfo>, RevenueError>;

    /// As [`by_key`](Self::by_key), for a caller that must tell a switched-off CRM from a missing
    /// company (a manual company link): a CRM that is on as a plugin but whose `crm.enabled`
    /// kill switch is off answers [`RevenueError::CrmUnavailable`]. The default is `by_key`.
    ///
    /// # Errors
    /// [`RevenueError::CrmUnavailable`] when the CRM is switched off, `Unavailable` when it fails.
    async fn by_key_strict(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<CompanyInfo>, RevenueError> {
        self.by_key(cx, key).await
    }

    /// The companies among `keys` the caller can see, in one call whatever the number of keys
    /// (the batch variant of [`by_key`](Self::by_key), PF-14): a key that does not exist, is not
    /// visible or is malformed is absent. A merged key is answered by its survivor, whose own
    /// key the answer carries.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the CRM fails.
    async fn by_keys(&self, cx: &Ctx, keys: &[String]) -> Result<Vec<CompanyInfo>, RevenueError>;

    /// Companies whose name matches `name` (a Revenue-side heuristic for the Unmapped queue),
    /// best first. At most 5.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the CRM fails.
    async fn search(&self, cx: &Ctx, name: &str) -> Result<Vec<CompanyInfo>, RevenueError>;

    /// The organization that exists only because Revenue's creation source made it of a customer
    /// at `domain` (ADR-0126 section 6); [`resolve`](Self::resolve) does not know it. The
    /// default is `None`.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the directory fails.
    async fn made_from_paying(
        &self,
        _cx: &Ctx,
        _project: Option<Uuid>,
        _domain: &str,
    ) -> Result<Option<CompanyInfo>, RevenueError> {
        Ok(None)
    }

    /// Creates the organization of a customer that pays since `since`, while an administrator has
    /// the creation source "Paying Stripe customers" on and for a customer that started after it
    /// was switched on. Answers whether [`made_from_paying`](Self::made_from_paying) knows it
    /// now. The default creates nothing.
    ///
    /// # Errors
    /// [`RevenueError::Unavailable`] when the directory fails.
    async fn create_paying(
        &self,
        _cx: &Ctx,
        _customer: &PayingCustomer,
        _since: wrapt_core::Timestamp,
    ) -> Result<bool, RevenueError> {
        Ok(false)
    }
}

/// A Stripe customer with a paid subscription and a business domain no company holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PayingCustomer {
    /// The project of the Stripe source (ADR-0112).
    pub project: Option<Uuid>,
    /// The domain.
    pub domain: String,
    /// The name in Stripe's billing details, if any.
    pub name: Option<String>,
}

/// No CRM: nothing resolves, nothing is found.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCrm;

#[async_trait]
impl CompanyDirectory for NoCrm {
    async fn resolve(&self, _cx: &Ctx, _hint: &str) -> Result<CompanyResolution, RevenueError> {
        Ok(CompanyResolution {
            company: None,
            rule: MatchRule::NoMatch,
            relationship: None,
        })
    }

    async fn by_key(&self, _cx: &Ctx, _key: &str) -> Result<Option<CompanyInfo>, RevenueError> {
        Ok(None)
    }

    async fn by_keys(&self, _cx: &Ctx, _keys: &[String]) -> Result<Vec<CompanyInfo>, RevenueError> {
        Ok(Vec::new())
    }

    async fn search(&self, _cx: &Ctx, _name: &str) -> Result<Vec<CompanyInfo>, RevenueError> {
        Ok(Vec::new())
    }
}

/// Whether a resolver answer may be applied without a person looking at it: a business-domain
/// rule (`DomainExact`) or an exact or normalised email, or a hand-made override. Free-mail,
/// disposable, internal, ignored and unknown domains, created persons, erased and no-match answers
/// never apply (D16).
#[must_use]
pub const fn applies_automatically(rule: MatchRule) -> bool {
    matches!(
        rule,
        MatchRule::DomainExact
            | MatchRule::EmailExact
            | MatchRule::EmailNormalised
            | MatchRule::Override
    )
}
