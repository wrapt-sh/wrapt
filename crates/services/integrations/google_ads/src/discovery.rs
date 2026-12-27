//! Account discovery (ADR-0108 section 3, plan D3).
//!
//! `listAccessibleCustomers` returns only the accounts the token reaches directly (and ignores
//! `login-customer-id`). Each accessible account is read for its facts; for every manager the
//! `customer_client` tree is read with that manager as `login-customer-id`, keeping the enabled
//! non-manager clients. Advertiser accounts are de-duplicated by id (a directly accessible
//! account stays direct).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::client::{ApiError, Client, Reader, Via};
use crate::gaql;

/// One advertiser account (a customer that is not a manager).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// The customer id (digits).
    pub id: String,
    /// The account's descriptive name.
    pub name: String,
    /// The account currency (ISO 4217).
    pub currency: String,
    /// The account time zone (IANA).
    pub time_zone: String,
    /// The manager to send as `login-customer-id` when reading this account: `None` for a
    /// directly accessible account.
    pub via_manager: Option<String>,
}

impl Account {
    /// The account as the connection's metadata keeps it.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "name": self.name,
            "currency": self.currency,
            "time_zone": self.time_zone,
        });
        if let (Some(manager), Some(map)) = (&self.via_manager, v.as_object_mut()) {
            map.insert("via_manager".to_owned(), Value::String(manager.clone()));
        }
        v
    }
}

/// What discovery found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Discovery {
    /// Every directly accessible customer id (managers included), in the order Google gave.
    pub accessible: Vec<String>,
    /// The advertiser accounts, de-duplicated by id.
    pub accounts: Vec<Account>,
    /// The name of each readable accessible customer, by id.
    pub names: Vec<(String, String)>,
}

fn text<'a>(row: &'a Value, group: &str, key: &str) -> Option<&'a str> {
    row.get(group)?.get(key)?.as_str()
}

fn account_of(row: &Value, group: &str, via: Option<&str>) -> Result<Account, ApiError> {
    let need = |key: &str| {
        text(row, group, key)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ApiError::Schema(format!("a {group} row has no {key}")))
    };
    Ok(Account {
        id: need("id")?,
        name: text(row, group, "descriptiveName")
            .unwrap_or_default()
            .to_owned(),
        currency: need("currencyCode")?,
        time_zone: need("timeZone")?,
        via_manager: via.map(str::to_owned),
    })
}

/// Reads one accessible customer's facts. `Ok(None)` when Google says the account cannot be
/// read (the account is skipped).
async fn read_facts(
    reader: &mut Reader<'_>,
    id: &str,
) -> Result<Option<(Account, bool)>, ApiError> {
    let rows = match reader.search_stream(id, gaql::customer_facts()).await {
        Ok(rows) => rows,
        Err(ApiError::Unavailable) => return Ok(None),
        Err(other) => return Err(other),
    };
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let manager = row
        .get("customer")
        .and_then(|c| c.get("manager"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok(Some((account_of(row, "customer", None)?, manager)))
}

/// How far a discovery got: what was read so far, so that a poll that stops (budget, throttle)
/// continues with the next call instead of starting over. Holds ids, names and ranges only.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Progress {
    /// The directly accessible customer ids, once `listAccessibleCustomers` was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    accessible: Option<Vec<String>>,
    /// How many accessible customers had their facts read.
    #[serde(default)]
    facts_next: usize,
    /// The managers found among them.
    #[serde(default)]
    managers: Vec<String>,
    /// How many managers had their clients read.
    #[serde(default)]
    managers_next: usize,
    #[serde(default)]
    accounts: Vec<Account>,
    #[serde(default)]
    names: Vec<(String, String)>,
}

/// Discovers the accounts a connection can read. `via.login_customer_id` is the configured
/// manager (sent on the direct reads); manager expansion always uses the manager itself.
///
/// # Errors
/// See [`ApiError`]; an account Google refuses to show is skipped, not an error.
pub async fn discover(client: &Client, via: Via<'_>) -> Result<Discovery, ApiError> {
    let found = discover_step(client, via, &mut Progress::default(), || true).await?;
    Ok(found.unwrap_or_default())
}

/// Continues a discovery from `progress`. `take` is asked before every call and says whether the
/// budget allows it; when it does not, `Ok(None)` is returned. Completed work stays in `progress`
/// also when an error is returned, so the next call continues with the call that failed.
///
/// # Errors
/// As [`discover`].
pub async fn discover_step(
    client: &Client,
    via: Via<'_>,
    progress: &mut Progress,
    mut take: impl FnMut() -> bool,
) -> Result<Option<Discovery>, ApiError> {
    if progress.accessible.is_none() {
        if !take() {
            return Ok(None);
        }
        let ids = client.reader(via).list_accessible_customers().await?;
        progress.accessible = Some(ids);
    }
    let accessible = progress.accessible.clone().unwrap_or_default();
    while let Some(id) = accessible.get(progress.facts_next) {
        if !take() {
            return Ok(None);
        }
        let mut reader = client.reader(via);
        if let Some((account, manager)) = read_facts(&mut reader, id).await? {
            progress.names.push((id.clone(), account.name.clone()));
            if manager {
                progress.managers.push(id.clone());
            } else if !progress.accounts.iter().any(|a| a.id == account.id) {
                progress.accounts.push(account);
            }
        }
        progress.facts_next += 1;
    }
    while let Some(manager) = progress.managers.get(progress.managers_next).cloned() {
        if !take() {
            return Ok(None);
        }
        let mut under = client.reader(Via {
            login_customer_id: Some(&manager),
            ..via
        });
        match under
            .search_stream(&manager, gaql::customer_clients())
            .await
        {
            Ok(rows) => {
                for row in &rows {
                    let is_manager = row
                        .get("customerClient")
                        .and_then(|c| c.get("manager"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let enabled = text(row, "customerClient", "status") == Some("ENABLED");
                    if is_manager || !enabled {
                        continue;
                    }
                    let account = account_of(row, "customerClient", Some(&manager))?;
                    if !progress.accounts.iter().any(|a| a.id == account.id) {
                        progress.accounts.push(account);
                    }
                }
            }
            Err(ApiError::Unavailable) => {}
            Err(other) => return Err(other),
        }
        progress.managers_next += 1;
    }
    Ok(Some(Discovery {
        accessible,
        accounts: std::mem::take(&mut progress.accounts),
        names: std::mem::take(&mut progress.names),
    }))
}
