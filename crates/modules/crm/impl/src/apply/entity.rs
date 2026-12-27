//! The entities `crm.field` patches: loading them as the caller may read them, naming their
//! fields, and the values, masks and inverses of those fields.

use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_crm_api::{CompanyPatch, DealPatch, PersonPatch};
use wrapt_db::Tx;

use crate::{
    pii,
    repo::{self, CompanyRow, DealRow, Guard, PersonRow, Which},
    service::Failure,
};

/// The three entity kinds of `crm.field`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Prefix {
    Company,
    Deal,
    Person,
}

impl Prefix {
    pub(super) fn of(reference: &str) -> Option<Self> {
        match reference.split_once('-')?.0 {
            "C" => Some(Self::Company),
            "D" => Some(Self::Deal),
            "P" => Some(Self::Person),
            _ => None,
        }
    }
}

/// A typed field patch.
pub(super) enum Patch {
    Company(CompanyPatch),
    Deal(DealPatch),
    Person(PersonPatch),
}

/// Whether a field holds personal data (D7): readable and writable with `dc:crm.pii` only.
pub(super) fn is_pii(key: &str) -> bool {
    matches!(key, "emails" | "phone" | "linkedin_url")
}

/// The flat field keys of a patch object: `custom` expands to `custom.<key>`.
pub(super) fn flatten(changes: &Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut out = Map::new();
    for (key, value) in changes {
        if key == "custom" {
            let Some(custom) = value.as_object() else {
                return Err("custom must be an object".into());
            };
            for (k, v) in custom {
                out.insert(format!("custom.{k}"), v.clone());
            }
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    Ok(out)
}

/// The patch object of flat keys: `custom.<key>` folds into `custom`.
pub(super) fn nest(flat: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    let mut custom = Map::new();
    for (key, value) in flat {
        match key.strip_prefix("custom.") {
            Some(k) => {
                custom.insert(k.to_owned(), value.clone());
            }
            None => {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    if !custom.is_empty() {
        out.insert("custom".into(), Value::Object(custom));
    }
    Value::Object(out)
}

/// Parses the flat keys into the patch of `prefix`; unknown fields and bad types are refused.
pub(super) fn parse_patch(prefix: Prefix, flat: &Map<String, Value>) -> Result<Patch, String> {
    let object = nest(flat);
    let bad = |_| "the proposed fields are invalid".to_owned();
    Ok(match prefix {
        Prefix::Company => Patch::Company(serde_json::from_value(object).map_err(bad)?),
        Prefix::Deal => Patch::Deal(serde_json::from_value(object).map_err(bad)?),
        Prefix::Person => Patch::Person(serde_json::from_value(object).map_err(bad)?),
    })
}

/// How personal values are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Show {
    Clear,
    Mask,
    Omit,
}

impl Show {
    /// What the viewer may see of personal values.
    pub(super) fn of(cx: &Ctx) -> Self {
        if pii::can_see(cx.principal()) {
            Self::Clear
        } else {
            Self::Mask
        }
    }
}

/// An entity as the caller may read it. Short-lived, so the size gap between variants is fine.
#[allow(clippy::large_enum_variant)]
pub(super) enum Loaded {
    Company(CompanyRow),
    Deal(DealRow),
    Person(PersonRow, Vec<(String, bool)>),
}

/// Reads one entity with the caller's visibility predicate; `lock` takes the row lock.
pub(super) async fn load(
    tx: &mut Tx,
    cx: &Ctx,
    prefix: Prefix,
    id: Uuid,
    lock: bool,
) -> Result<Loaded, Failure> {
    let p = cx.principal();
    Ok(match prefix {
        Prefix::Company => {
            Loaded::Company(repo::read_company(tx, p, Which::Id(id), false, lock).await?)
        }
        Prefix::Deal => Loaded::Deal(repo::read_deal(tx, p, Which::Id(id), false, lock).await?),
        Prefix::Person => {
            let row = repo::read_person(tx, p, Which::Id(id), lock).await?;
            let emails = sqlx::query(
                "SELECT email, is_primary FROM crm.person_email WHERE person_id = $1 ORDER BY is_primary DESC, email",
            )
            .bind(row.id)
            .fetch_all(&mut **tx)
            .await?
            .iter()
            .map(|r| Ok((r.try_get("email")?, r.try_get("is_primary")?)))
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
            Loaded::Person(row, emails)
        }
    })
}

fn custom_of(custom: &Value, key: &str) -> Value {
    custom.get(key).cloned().unwrap_or(Value::Null)
}

fn id_value(id: Option<Uuid>) -> Value {
    id.map_or(Value::Null, |id| json!(id))
}

impl Loaded {
    pub(super) fn id(&self) -> Uuid {
        match self {
            Self::Company(r) => r.id,
            Self::Deal(r) => r.id,
            Self::Person(r, _) => r.id,
        }
    }

    pub(super) fn version(&self) -> Version {
        match self {
            Self::Company(r) => r.version,
            Self::Deal(r) => r.version,
            Self::Person(r, _) => r.version,
        }
    }

    pub(super) fn guard(&self) -> Guard<'_> {
        match self {
            Self::Company(r) => r.guard(),
            Self::Deal(r) => r.guard(),
            Self::Person(r, _) => r.guard(),
        }
    }

    /// The company this entity belongs to on the timeline (persons belong to none).
    pub(super) fn company_id(&self) -> Option<Uuid> {
        match self {
            Self::Company(r) => Some(r.id),
            Self::Deal(r) => Some(r.company_id),
            Self::Person(..) => None,
        }
    }

    /// The current value of one field; `None` when `show` omits a personal value or the entity
    /// has no such field.
    pub(super) fn value(&self, key: &str, show: Show) -> Option<Value> {
        if is_pii(key) && show == Show::Omit {
            return None;
        }
        if let Some(k) = key.strip_prefix("custom.") {
            return Some(match self {
                Self::Company(r) => custom_of(&r.custom, k),
                Self::Deal(r) => custom_of(&r.custom, k),
                Self::Person(r, _) => custom_of(&r.custom, k),
            });
        }
        Some(match (self, key) {
            (Self::Company(r), "name") => json!(r.name),
            (Self::Company(r), "website") => json!(r.website),
            (Self::Company(r), "owner_id") => id_value(r.owner_id),
            (Self::Company(r), "source") => json!(r.source),
            (Self::Company(r), "relationship") => json!(r.relationship),
            (Self::Company(r), "status") => json!(r.status),
            (Self::Deal(r), "stage") => json!(r.stage_key),
            (Self::Deal(r), "owner_id") => id_value(r.owner_id),
            // A one-time price keeps its amount in the one-time column, and a typed value is
            // that amount: the diff and the inverse carry it, not an empty monthly value.
            (Self::Deal(r), "value_cents") => json!(r.value_cents.or(r.value_one_time_cents)),
            (Self::Deal(r), "price_id") => json!(r.price_id),
            (Self::Deal(r), "quantity") => json!(r.quantity),
            (Self::Deal(r), "source") => json!(r.source),
            (Self::Person(r, _), "full_name") => json!(r.full_name),
            (Self::Person(_, emails), "emails") => Value::Array(
                emails
                    .iter()
                    .map(|(email, primary)| {
                        let shown = if show == Show::Mask {
                            pii::mask_email(email)
                        } else {
                            email.clone()
                        };
                        json!({"email": shown, "primary": primary})
                    })
                    .collect(),
            ),
            (Self::Person(r, _), "phone") => match (&r.phone, show) {
                (Some(phone), Show::Mask) => json!(pii::mask_phone(phone)),
                (phone, _) => json!(phone),
            },
            (Self::Person(r, _), "linkedin_url") => match (&r.linkedin_url, show) {
                (Some(_), Show::Mask) => Value::Null,
                (url, _) => json!(url),
            },
            _ => return None,
        })
    }

    /// The current values of `keys` as the viewer may read them.
    pub(super) fn values(&self, keys: &[String], show: Show) -> Map<String, Value> {
        keys.iter()
            .filter_map(|k| self.value(k, show).map(|v| (k.clone(), v)))
            .collect()
    }
}

/// Masks a personal value for a viewer who lacks the class.
pub(super) fn mask(key: &str, value: &Value) -> Value {
    match key {
        "phone" => value
            .as_str()
            .map_or(Value::Null, |p| json!(pii::mask_phone(p))),
        "linkedin_url" => Value::Null,
        "emails" => Value::Array(
            value
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    json!({
                        "email": e["email"].as_str().map_or(String::new(), pii::mask_email),
                        "primary": e["primary"],
                    })
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}
