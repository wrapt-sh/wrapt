//! The fake's in-memory store and the pure list, retrieve and create logic (DT7a D12).
//!
//! Nothing here reads a clock or a random source: every answer is a function of the objects
//! added and the requests made, in order.

use std::collections::HashMap;

use bytes::Bytes;
use serde_json::{Map, Value, json};

use super::fixtures::Fixtures;
use crate::resources::Resource;

/// Stripe's default page and the size of an invoice's embedded line page.
const DEFAULT_PAGE: usize = 10;
/// Stripe's cap on `types[]`.
const MAX_TYPES: usize = 20;

/// A Stripe error answer.
#[derive(Debug, Clone)]
pub(crate) struct ApiError {
    pub status: u16,
    pub kind: &'static str,
    pub code: Option<&'static str>,
    pub param: Option<String>,
    pub message: String,
}

impl ApiError {
    pub fn invalid(code: Option<&'static str>, param: Option<&str>, message: String) -> Self {
        Self {
            status: 400,
            kind: "invalid_request_error",
            code,
            param: param.map(str::to_owned),
            message,
        }
    }

    pub fn body(&self) -> Value {
        let mut e = Map::new();
        if let Some(c) = self.code {
            e.insert("code".to_owned(), json!(c));
        }
        e.insert("message".to_owned(), json!(self.message));
        if let Some(p) = &self.param {
            e.insert("param".to_owned(), json!(p));
        }
        e.insert("type".to_owned(), json!(self.kind));
        json!({ "error": Value::Object(e) })
    }
}

/// What a replayed `POST` remembers.
struct Remembered {
    fingerprint: String,
    body: Bytes,
}

/// A `POST` answer: the body and whether it is a replay.
pub(crate) struct Created {
    pub body: Bytes,
    pub replayed: bool,
}

#[derive(Default)]
pub(crate) struct Store {
    objects: HashMap<Resource, Vec<Value>>,
    /// One explicitly ordered line sequence per invoice id (never sorted).
    lines: HashMap<String, Vec<Value>>,
    customers_created: u64,
    remembered: HashMap<String, Remembered>,
}

fn text(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(o) => o.get("id").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

/// The sort and filter time: `created`, or `date` for invoice items (they have no `created`).
fn created_of(v: &Value) -> i64 {
    v.get("created")
        .or_else(|| v.get("date"))
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn pairs<'a>(query: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    query
        .iter()
        .filter(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
        .collect()
}

fn one<'a>(query: &'a [(String, String)], key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn noun(resource: Resource) -> &'static str {
    match resource {
        Resource::Customers => "customer",
        Resource::Products => "product",
        Resource::Prices => "price",
        Resource::Subscriptions => "subscription",
        Resource::SubscriptionItems => "subscription_item",
        Resource::Invoices => "invoice",
        Resource::InvoiceItems => "invoiceitem",
        Resource::Charges => "charge",
        Resource::Refunds => "refund",
        Resource::CreditNotes => "credit note",
        Resource::BalanceTransactions => "balance_transaction",
        Resource::CheckoutSessions => "checkout.session",
        Resource::Events => "event",
    }
}

/// Equality filters a list takes besides the special ones.
fn filters(resource: Resource) -> &'static [&'static str] {
    match resource {
        Resource::Customers => &["email"],
        Resource::Subscriptions => &["customer"],
        Resource::SubscriptionItems => &["subscription"],
        Resource::Invoices => &["customer", "subscription", "status"],
        Resource::InvoiceItems => &["customer", "invoice"],
        Resource::Charges => &["customer", "payment_intent"],
        Resource::Refunds => &["charge", "payment_intent"],
        Resource::CreditNotes => &["customer", "invoice"],
        Resource::BalanceTransactions => &["source", "type"],
        Resource::CheckoutSessions => &["customer", "subscription"],
        Resource::Events => &["type"],
        Resource::Products | Resource::Prices => &[],
    }
}

/// Prices are served without `tiers` and `currency_options` unless expanded, and a currency
/// option is served without its `tiers` unless `currency_options.<code>.tiers` is expanded
/// (Stripe lists them as separately expandable). Expanding a nested name shows its parent.
fn hide_unexpanded_price_fields(map: &mut Map<String, Value>, expand: &[String]) {
    let asked = |name: &str| expand.iter().any(|e| e == name);
    if !asked("tiers") {
        map.remove("tiers");
    }
    let nested = expand.iter().any(|e| e.starts_with("currency_options."));
    if !asked("currency_options") && !nested {
        map.remove("currency_options");
        return;
    }
    if let Some(Value::Object(options)) = map.get_mut("currency_options") {
        for (code, option) in options.iter_mut() {
            if !asked(&format!("currency_options.{code}.tiers"))
                && let Some(o) = option.as_object_mut()
            {
                o.remove("tiers");
            }
        }
    }
}

/// The reference fields `expand[]` can replace by the referenced object.
fn reference(field: &str) -> Option<Resource> {
    match field {
        "balance_transaction" => Some(Resource::BalanceTransactions),
        "customer" => Some(Resource::Customers),
        "charge" => Some(Resource::Charges),
        "invoice" => Some(Resource::Invoices),
        "subscription" => Some(Resource::Subscriptions),
        _ => None,
    }
}

fn type_matches(event_type: &str, pattern: &str) -> bool {
    event_type == pattern
        || pattern
            .strip_suffix('*')
            .is_some_and(|prefix| prefix.ends_with('.') && event_type.starts_with(prefix))
}

fn parse_int(query: &[(String, String)], key: &str) -> Result<Option<i64>, ApiError> {
    one(query, key).map_or(Ok(None), |v| {
        v.parse::<i64>().map(Some).map_err(|_| {
            ApiError::invalid(
                Some("parameter_invalid_integer"),
                Some(key),
                format!("Invalid integer: {v}"),
            )
        })
    })
}

impl Store {
    pub fn from_fixtures(fixtures: &Fixtures) -> Self {
        let mut store = Self::default();
        for resource in ALL {
            for object in fixtures.resource(resource) {
                store.insert(resource, object.clone());
            }
        }
        let ids: Vec<String> = fixtures
            .resource(Resource::Invoices)
            .iter()
            .filter_map(|i| i["id"].as_str().map(str::to_owned))
            .collect();
        for id in ids {
            let seq = fixtures.invoice_lines(&id);
            store.set_lines(&id, seq);
        }
        store
    }

    /// Adds `object`, replacing one with the same id. An invoice without a line sequence takes
    /// its embedded `lines.data` as the sequence.
    pub fn insert(&mut self, resource: Resource, object: Value) {
        let id = object["id"].as_str().unwrap_or_default().to_owned();
        if resource == Resource::Invoices && !self.lines.contains_key(&id) {
            let seq = object["lines"]["data"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            self.lines.insert(id.clone(), seq);
        }
        let list = self.objects.entry(resource).or_default();
        if let Some(slot) = list.iter_mut().find(|o| o["id"] == id.as_str()) {
            *slot = object;
        } else {
            list.push(object);
        }
    }

    pub fn set_lines(&mut self, invoice_id: &str, lines: Vec<Value>) {
        self.lines.insert(invoice_id.to_owned(), lines);
    }

    /// Ids in the order a list serves them.
    pub fn ids(&self, resource: Resource) -> Vec<String> {
        self.sorted(resource)
            .iter()
            .filter_map(|o| o["id"].as_str().map(str::to_owned))
            .collect()
    }

    fn sorted(&self, resource: Resource) -> Vec<&Value> {
        let mut all: Vec<&Value> = self
            .objects
            .get(&resource)
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        all.sort_by(|a, b| {
            let key = |v: &Value| {
                (
                    created_of(v),
                    v["id"].as_str().unwrap_or_default().to_owned(),
                )
            };
            key(b).cmp(&key(a))
        });
        all
    }

    fn find(&self, resource: Resource, id: &str) -> Option<&Value> {
        self.objects.get(&resource)?.iter().find(|o| o["id"] == id)
    }

    /// The object as served: invoices with the first page of their sequence, prices without
    /// `tiers` unless expanded, and each expanded reference replaced by its object.
    fn serve(&self, resource: Resource, object: &Value, expand: &[String]) -> Value {
        let mut out = object.clone();
        let Some(map) = out.as_object_mut() else {
            return out;
        };
        if resource == Resource::Invoices {
            let id = object["id"].as_str().unwrap_or_default();
            let seq = self.lines.get(id).map_or(&[][..], Vec::as_slice);
            let mut lines = object
                .get("lines")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_else(|| {
                    let mut m = Map::new();
                    m.insert("object".to_owned(), json!("list"));
                    m.insert("url".to_owned(), json!(format!("/v1/invoices/{id}/lines")));
                    m
                });
            lines.insert(
                "data".to_owned(),
                Value::Array(seq.iter().take(DEFAULT_PAGE).cloned().collect()),
            );
            lines.insert("has_more".to_owned(), json!(seq.len() > DEFAULT_PAGE));
            map.insert("lines".to_owned(), Value::Object(lines));
        }
        if resource == Resource::Prices {
            hide_unexpanded_price_fields(map, expand);
        }
        for field in expand {
            let Some(target) = reference(field) else {
                continue;
            };
            let Some(Value::String(id)) = map.get(field.as_str()) else {
                continue;
            };
            if let Some(found) = self.find(target, id) {
                let inner = self.serve(target, found, &[]);
                map.insert(field.clone(), inner);
            }
        }
        out
    }

    /// `GET` of a list endpoint.
    pub fn list(&self, resource: Resource, query: &[(String, String)]) -> Result<Value, ApiError> {
        let limit = match parse_int(query, "limit")? {
            None => DEFAULT_PAGE,
            Some(n) if (1..=100).contains(&n) => usize::try_from(n).unwrap_or(DEFAULT_PAGE),
            Some(_) => {
                return Err(ApiError::invalid(
                    None,
                    Some("limit"),
                    "Invalid limit: must be between 1 and 100".to_owned(),
                ));
            }
        };
        if resource == Resource::SubscriptionItems
            && one(query, "subscription").is_none_or(str::is_empty)
        {
            return Err(ApiError::invalid(
                Some("parameter_missing"),
                Some("subscription"),
                "Missing required param: subscription.".to_owned(),
            ));
        }
        let types = pairs(query, "types[]");
        if types.len() > MAX_TYPES {
            return Err(ApiError::invalid(
                None,
                Some("types"),
                format!(
                    "You passed {} event types; at most {MAX_TYPES} are allowed.",
                    types.len()
                ),
            ));
        }
        let windows = [
            ("created[gt]", i64::MIN),
            ("created[gte]", i64::MIN),
            ("created[lt]", i64::MAX),
            ("created[lte]", i64::MAX),
            ("created", i64::MIN),
        ];
        let mut bounds = HashMap::new();
        for (key, _) in windows {
            if let Some(n) = parse_int(query, key)? {
                bounds.insert(key, n);
            }
        }

        let sorted = self.sorted(resource);
        let start = match one(query, "starting_after") {
            None => 0,
            Some(after) => {
                let Some(at) = sorted.iter().position(|o| o["id"] == after) else {
                    return Err(ApiError::invalid(
                        Some("resource_missing"),
                        Some("starting_after"),
                        format!("No such {}: '{after}'", noun(resource)),
                    ));
                };
                at + 1
            }
        };
        let status = one(query, "status");
        let keep = |o: &Value| -> bool {
            let created = created_of(o);
            if bounds.get("created[gt]").is_some_and(|b| created <= *b)
                || bounds.get("created[gte]").is_some_and(|b| created < *b)
                || bounds.get("created[lt]").is_some_and(|b| created >= *b)
                || bounds.get("created[lte]").is_some_and(|b| created > *b)
                || bounds.get("created").is_some_and(|b| created != *b)
            {
                return false;
            }
            if resource == Resource::Subscriptions {
                let s = o["status"].as_str().unwrap_or_default();
                match status {
                    None => {
                        if s == "canceled" {
                            return false;
                        }
                    }
                    Some("all") => {}
                    Some(want) => {
                        if s != want {
                            return false;
                        }
                    }
                }
            }
            if matches!(resource, Resource::Prices | Resource::Products)
                && let Some(want) = one(query, "active")
                && o["active"].as_bool().map(|a| a.to_string()).as_deref() != Some(want)
            {
                return false;
            }
            for field in filters(resource) {
                if let Some(want) = one(query, field)
                    && text(o, field).as_deref() != Some(want)
                {
                    return false;
                }
            }
            if resource == Resource::Events && !types.is_empty() {
                let t = o["type"].as_str().unwrap_or_default();
                if !types.iter().any(|p| type_matches(t, p)) {
                    return false;
                }
            }
            true
        };
        let expand: Vec<String> = pairs(query, "expand[]")
            .into_iter()
            .filter_map(|e| e.strip_prefix("data.").map(str::to_owned))
            .collect();
        let mut matching = sorted.into_iter().skip(start).filter(|o| keep(o));
        let page: Vec<&Value> = matching.by_ref().take(limit).collect();
        let has_more = matching.next().is_some();
        let data: Vec<Value> = page
            .into_iter()
            .map(|o| self.serve(resource, o, &expand))
            .collect();
        Ok(json!({
            "object": "list",
            "data": data,
            "has_more": has_more,
            "url": resource.list_path(),
        }))
    }

    /// `GET` of one object.
    pub fn retrieve(
        &self,
        resource: Resource,
        id: &str,
        query: &[(String, String)],
    ) -> Result<Value, ApiError> {
        let Some(object) = self.find(resource, id) else {
            return Err(missing(resource, id));
        };
        let expand: Vec<String> = pairs(query, "expand[]")
            .into_iter()
            .filter(|e| !e.starts_with("data."))
            .map(str::to_owned)
            .collect();
        Ok(self.serve(resource, object, &expand))
    }

    /// `GET /v1/invoices/{id}/lines`: a slice of the invoice's one sequence.
    pub fn invoice_lines(
        &self,
        invoice_id: &str,
        query: &[(String, String)],
    ) -> Result<Value, ApiError> {
        if self.find(Resource::Invoices, invoice_id).is_none() {
            return Err(missing(Resource::Invoices, invoice_id));
        }
        let seq = self.lines.get(invoice_id).map_or(&[][..], Vec::as_slice);
        let limit = match parse_int(query, "limit")? {
            None => DEFAULT_PAGE,
            Some(n) if (1..=100).contains(&n) => usize::try_from(n).unwrap_or(DEFAULT_PAGE),
            Some(_) => {
                return Err(ApiError::invalid(
                    None,
                    Some("limit"),
                    "Invalid limit: must be between 1 and 100".to_owned(),
                ));
            }
        };
        let start = match one(query, "starting_after") {
            None => 0,
            Some(after) => {
                let Some(at) = seq.iter().position(|l| l["id"] == after) else {
                    return Err(ApiError::invalid(
                        Some("resource_missing"),
                        Some("starting_after"),
                        format!("No such line item: '{after}'"),
                    ));
                };
                at + 1
            }
        };
        let rest = seq.get(start..).unwrap_or_default();
        Ok(json!({
            "object": "list",
            "data": rest.iter().take(limit).cloned().collect::<Vec<_>>(),
            "has_more": rest.len() > limit,
            "url": format!("/v1/invoices/{invoice_id}/lines"),
        }))
    }

    /// `POST /v1/customers` with Stripe's idempotency semantics. `created_at` is the fixed
    /// clock; the id comes from a counter.
    pub fn create_customer(
        &mut self,
        form: &[(String, String)],
        key: Option<&str>,
        created_at: i64,
    ) -> Result<Created, ApiError> {
        let mut sorted: Vec<&(String, String)> = form.iter().collect();
        sorted.sort();
        let fingerprint = sorted
            .iter()
            .map(|(k, v)| format!("{k}\u{0}{v}"))
            .collect::<Vec<_>>()
            .join("\u{1}");
        if let Some(k) = key
            && let Some(r) = self.remembered.get(k)
        {
            if r.fingerprint != fingerprint {
                return Err(ApiError {
                    status: 400,
                    kind: "idempotency_error",
                    code: None,
                    param: None,
                    message: "Keys for idempotent requests can only be used with the same parameters they were first used with.".to_owned(),
                });
            }
            return Ok(Created {
                body: r.body.clone(),
                replayed: true,
            });
        }
        self.customers_created += 1;
        let n = self.customers_created;
        let mut customer = json!({
            "id": format!("cus_DT7aCreated{n:04}"),
            "object": "customer",
            "address": null,
            "balance": 0,
            "created": created_at,
            "currency": null,
            "default_source": null,
            "delinquent": false,
            "description": null,
            "discount": null,
            "email": null,
            "invoice_prefix": format!("DT7C{n:04}"),
            "invoice_settings": {
                "custom_fields": null,
                "default_payment_method": null,
                "footer": null,
                "rendering_options": null
            },
            "livemode": false,
            "metadata": {},
            "name": null,
            "next_invoice_sequence": 1,
            "phone": null,
            "preferred_locales": [],
            "shipping": null,
            "tax_exempt": "none",
            "test_clock": null
        });
        for (k, v) in form {
            set_path(&mut customer, k, v);
        }
        let body = Bytes::from(serde_json::to_vec(&customer).unwrap_or_default());
        self.insert(Resource::Customers, customer);
        if let Some(k) = key {
            self.remembered.insert(
                k.to_owned(),
                Remembered {
                    fingerprint,
                    body: body.clone(),
                },
            );
        }
        Ok(Created {
            body,
            replayed: false,
        })
    }
}

fn missing(resource: Resource, id: &str) -> ApiError {
    ApiError::invalid(
        Some("resource_missing"),
        Some("id"),
        format!("No such {}: '{id}'", noun(resource)),
    )
    .with_status(404)
}

impl ApiError {
    fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }
}

/// Sets `a[b][c]` style `path` in `target` to the string `value`.
fn set_path(target: &mut Value, path: &str, value: &str) {
    let mut parts: Vec<&str> = Vec::new();
    let (head, mut rest) = path.split_once('[').map_or((path, ""), |(h, r)| (h, r));
    parts.push(head);
    while let Some((inner, after)) = rest.split_once(']') {
        parts.push(inner);
        rest = after.strip_prefix('[').unwrap_or("");
    }
    let mut cur = target;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            return;
        }
        let Some(map) = cur.as_object_mut() else {
            return;
        };
        if i + 1 == parts.len() {
            map.insert((*part).to_owned(), Value::String(value.to_owned()));
            return;
        }
        let slot = map.entry((*part).to_owned()).or_insert(Value::Null);
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        cur = slot;
    }
}

/// Every resource with a store.
pub(crate) const ALL: [Resource; 13] = [
    Resource::Customers,
    Resource::Products,
    Resource::Prices,
    Resource::Subscriptions,
    Resource::SubscriptionItems,
    Resource::Invoices,
    Resource::InvoiceItems,
    Resource::Charges,
    Resource::Refunds,
    Resource::CreditNotes,
    Resource::BalanceTransactions,
    Resource::CheckoutSessions,
    Resource::Events,
];
