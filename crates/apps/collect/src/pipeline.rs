//! The edge's processing pipeline (ADR-0060 steps 3 to 6, plan DT3 D7 to D12): a request's
//! messages become event rows, consent-record rows, identify-trait rows and forwarding-context
//! rows, plus the per-message rejections, the counters and the cookies to set.
//!
//! Plain synchronous code with no HTTP and no sinks; the routes, batching and sinks call it.

use std::collections::BTreeMap;
use std::net::IpAddr;

use ipnet::IpNet;
use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_analytics_api::{CollectSnapshot, HostEntry, PropertyKind, SnapshotProperty};
use wrapt_analytics_ingest::ids;
use wrapt_analytics_ingest::rows::{
    ConsentRecordRow, EventRow, ForwardContextRow, IdentifyPiiRow, enums,
};

use crate::consent::{self, Decision, DropReason, IdMode, Region};
use crate::cookies::{
    self, RequestCookies, SetCookie, campaign_hash, decide_session, id_cookie, mirror_analytics,
    new_uuid_v7, valid_uuid_v7,
};
use crate::enrich::url::find_host;
use crate::enrich::{Enricher, Location, Whereabouts};
use crate::forward;
use crate::identity::{find_salt, local_day, property_tz, visitor_hash};
use crate::normalise::{NormaliseCtx, Normalised, RejectReason, Rejection, normalise};
use crate::privacy::{self, MAX_PROPERTIES_BYTES, Redactions};
use crate::registry::{self, SchemaCounts};
use crate::wire::MessageType;

/// Identifiers longer than this are not stored.
const MAX_ID_CHARS: usize = 128;

/// Which endpoint the request came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// `/v1/e` and `/_hx/e`: the browser tracker; the region policy is enforced.
    Browser,
    /// `/v1/batch`: server SDKs and the CLI; consent passes through.
    Server,
}

/// What the pipeline needs to know about one request.
#[derive(Debug, Clone)]
pub struct RequestContext<'a> {
    /// The endpoint.
    pub endpoint: Endpoint,
    /// The property the key or host resolved to.
    pub property: &'a SnapshotProperty,
    /// The snapshot (salts, forward goals, policy version).
    pub snapshot: &'a CollectSnapshot,
    /// The client address, from [`Enricher::client_ip`]; never stored.
    pub client_ip: Option<IpAddr>,
    /// A second address the request names for the visitor (ADR-0133 section 4).
    pub hint_ip: Option<IpAddr>,
    /// The request's `User-Agent`.
    pub user_agent: &'a str,
    /// The request's cookies.
    pub cookies: &'a RequestCookies,
    /// The CDN's country header value.
    pub country_header: Option<&'a str>,
    /// The CDN's region header value.
    pub region_header: Option<&'a str>,
    /// When the edge received the request.
    pub received_at: Timestamp,
    /// The body's `sentAt`, when valid.
    pub sent_at: Option<Timestamp>,
    /// The ingest batch the rows will belong to.
    pub batch_id: Uuid,
}

/// Everything the pipeline produced for a request.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Rows for `analytics.events`.
    pub events: Vec<EventRow>,
    /// Rows for `analytics.consent_records`.
    pub consent_records: Vec<ConsentRecordRow>,
    /// Rows for `analytics.identify_pii_queue`.
    pub identify_rows: Vec<IdentifyPiiRow>,
    /// Rows for `analytics.forward_context`.
    pub forward_rows: Vec<ForwardContextRow>,
    /// Refused messages, reported to the sender.
    pub rejected: Vec<Rejection>,
    /// Messages dropped without being stored, by reason (counted, not reported).
    pub dropped: BTreeMap<DropReason, u64>,
    /// Personal-data removals by kind.
    pub pii_redactions: BTreeMap<&'static str, u64>,
    /// Deny-listed URL parameters removed.
    pub params_removed: u64,
    /// The registry check's counts: schema statuses, violations by rule, `pii` actions.
    pub schema: SchemaCounts,
    /// The `_hx_id` to set, when one was issued.
    pub set_id: Option<SetCookie>,
    /// The `_hx_sid` to set (slides on every request that stores a cookie-mode event).
    pub set_sid: Option<SetCookie>,
    /// Messages in the request.
    pub received: usize,
}

impl Outcome {
    /// Messages that were not refused (dropped ones count: the sender cannot act on a drop).
    #[must_use]
    pub fn accepted(&self) -> usize {
        self.received - self.rejected.len()
    }

    /// Refusals counted by reason name.
    #[must_use]
    pub fn rejection_counts(&self) -> BTreeMap<&'static str, u64> {
        crate::normalise::count_reasons(&self.rejected)
    }

    fn drop_one(&mut self, reason: DropReason) {
        *self.dropped.entry(reason).or_insert(0) += 1;
    }
}

/// The pipeline.
pub struct Pipeline {
    enricher: Enricher,
    /// The key of the registry's `hash` pii rule (`[collect] pii_pepper`, ADR-0019); never in the
    /// snapshot. Without it a `hash` rule removes the property.
    pii_pepper: Option<Vec<u8>>,
}

struct Pending {
    n: Normalised,
    id_mode: IdMode,
    analytics: i8,
}

fn country_bytes(code: Option<&str>) -> [u8; 2] {
    code.and_then(|c| <[u8; 2]>::try_from(c.as_bytes()).ok())
        .unwrap_or(*b"ZZ")
}

fn clean_id(id: &str) -> String {
    if id.chars().count() > MAX_ID_CHARS {
        String::new()
    } else {
        id.to_owned()
    }
}

fn millis(t: Timestamp) -> i64 {
    t.as_millisecond()
}

fn json_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "{}".to_owned())
}

impl Pipeline {
    /// A pipeline over an enricher.
    #[must_use]
    pub fn new(enricher: Enricher) -> Self {
        Self {
            enricher,
            pii_pepper: None,
        }
    }

    /// Sets the pepper that keys the registry's `hash` pii rule; `None` or empty leaves the rule
    /// acting as `remove`.
    #[must_use]
    pub fn with_pii_pepper(mut self, pepper: Option<Vec<u8>>) -> Self {
        self.pii_pepper = pepper.filter(|p| !p.is_empty());
        self
    }

    /// The enricher (client address, geo).
    #[must_use]
    pub fn enricher(&self) -> &Enricher {
        &self.enricher
    }

    fn is_internal(ctx: &RequestContext<'_>) -> bool {
        ctx.cookies.internal
            || ctx.client_ip.is_some_and(|ip| {
                ctx.property
                    .internal_networks
                    .iter()
                    .filter_map(|n| n.parse::<IpNet>().ok())
                    .any(|n| n.contains(&ip))
            })
    }

    /// Processes the raw messages of one request.
    #[must_use]
    pub fn process(&self, ctx: &RequestContext<'_>, messages: Vec<Value>) -> Outcome {
        let property = ctx.property;
        let browser = ctx.endpoint == Endpoint::Browser;
        let tz = property_tz(property);
        let mut out = Outcome {
            received: messages.len(),
            ..Outcome::default()
        };
        let mut redactions = Redactions::default();

        let (location, region): (Location, Option<Region>) = if browser {
            let from = Whereabouts {
                ip: ctx.client_ip,
                hint: ctx.hint_ip,
                country_header: ctx.country_header,
                region_header: ctx.region_header,
            };
            let (location, region) = self.enricher.region(&property.consent_policy, &from);
            (location, Some(region))
        } else {
            (Location::default(), None)
        };
        let ua = browser.then(|| self.enricher.user_agent(ctx.user_agent));
        let is_internal = browser && Self::is_internal(ctx);

        let nctx = NormaliseCtx {
            property_id: property.id,
            received_at: ctx.received_at,
            sent_at: ctx.sent_at,
            default_source: if browser {
                enums::SOURCE_WEB
            } else {
                enums::SOURCE_SERVER
            },
        };

        // Pass 1: normalise, gate, split evidence from events.
        let mut pending: Vec<Pending> = Vec::new();
        for (index, raw) in messages.into_iter().enumerate() {
            let mut n = match normalise(index, raw, &nctx) {
                Ok(n) => n,
                Err(rejection) => {
                    out.rejected.push(rejection);
                    continue;
                }
            };
            let is_consent_event = n.kind == MessageType::Track && n.event == "$consent";
            if is_consent_event && !n.evidence {
                // consent evidence is accepted only as evidence, never as an ordinary event
                out.rejected.push(Rejection {
                    index,
                    message_id: n.client_message_id.clone(),
                    reason: RejectReason::InvalidMessage,
                });
                continue;
            }
            if !is_consent_event {
                n.evidence = false;
            }
            if browser
                && property.kind == PropertyKind::Web
                && find_host(&property.hosts, &n.page.host).is_none()
            {
                out.drop_one(DropReason::HostNotAllowed);
                continue;
            }
            if n.evidence {
                let row = self.consent_record(ctx, &n, region.as_ref(), &location, &tz);
                out.consent_records.push(row);
                continue;
            }
            let decision = match &region {
                Some(r) => consent::decide(r.mode, n.consent.analytics, n.kind),
                None => consent::decide_server(n.consent.analytics),
            };
            match decision {
                Decision::Drop(reason) => out.drop_one(reason),
                Decision::Store { id_mode, analytics } => {
                    if !browser
                        && clean_id(&n.user_id).is_empty()
                        && clean_id(&n.anonymous_id).is_empty()
                    {
                        out.rejected.push(Rejection {
                            index,
                            message_id: n.client_message_id.clone(),
                            reason: RejectReason::MissingIdentity,
                        });
                        continue;
                    }
                    pending.push(Pending {
                        n,
                        id_mode,
                        analytics,
                    });
                }
            }
        }

        // Request level: the issuer rule, `_hx_id` and `_hx_sid` (browser only).
        let mut request_id: Option<String> = None;
        let mut session_id: Option<String> = None;
        if let Some(region) = &region {
            let mirror_ok = mirror_analytics(ctx.cookies.consent.as_deref()) == Some(true);
            let id_allowed = region.mode == wrapt_analytics_api::ConsentMode::Full || mirror_ok;
            if id_allowed {
                let candidates: Vec<&Pending> = pending
                    .iter()
                    .filter(|p| p.id_mode == IdMode::Cookie && !p.n.consent.form_basis)
                    .collect();
                request_id = ctx.cookies.id.as_deref().and_then(valid_uuid_v7);
                if !candidates.is_empty() {
                    if request_id.is_none() {
                        let id = candidates
                            .iter()
                            .find_map(|p| valid_uuid_v7(&p.n.anonymous_id))
                            .unwrap_or_else(|| new_uuid_v7(ctx.received_at).to_string());
                        out.set_id = Some(id_cookie(&id, property.cookie_domain.as_deref()));
                        request_id = Some(id);
                    }
                    let hash = candidates
                        .iter()
                        .map(|p| &p.n.campaign)
                        .find(|c| {
                            !c.utm_source.is_empty()
                                || !c.utm_campaign.is_empty()
                                || !c.click_id.is_empty()
                        })
                        .map(|c| {
                            campaign_hash(&[
                                &c.utm_source,
                                &c.utm_campaign,
                                &c.click_id_type,
                                &c.click_id,
                            ])
                        })
                        .unwrap_or_default();
                    let session = decide_session(
                        ctx.cookies.sid.as_deref(),
                        &hash,
                        ctx.received_at,
                        &tz,
                        property.cookie_domain.as_deref(),
                    );
                    session_id = Some(session.session_id);
                    out.set_sid = Some(session.cookie);
                }
            }
        }

        // Pass 2: identities and rows.
        for p in pending {
            let Pending {
                n,
                id_mode,
                analytics,
            } = p;
            let form = n.consent.form_basis;
            let cookie_mode = id_mode == IdMode::Cookie;

            let (mut anonymous_id, mut user_id) = (String::new(), String::new());
            let mut final_mode = id_mode;
            if browser {
                if cookie_mode {
                    user_id = clean_id(&n.user_id);
                    anonymous_id = clean_id(&n.anonymous_id);
                    if anonymous_id.is_empty() && !form {
                        anonymous_id = request_id.clone().unwrap_or_default();
                    }
                    if anonymous_id.is_empty() && user_id.is_empty() {
                        final_mode = IdMode::Cookieless;
                    }
                }
            } else {
                user_id = clean_id(&n.user_id);
                anonymous_id = clean_id(&n.anonymous_id);
            }

            let day = local_day(n.timestamp, &tz);
            let (person_id, hash) = if browser && final_mode == IdMode::Cookieless {
                let Some(ip) = ctx.client_ip else {
                    out.drop_one(DropReason::NoClientIp);
                    continue;
                };
                let Some(salt) = find_salt(ctx.snapshot, property.id, day) else {
                    out.drop_one(DropReason::NoSalt);
                    continue;
                };
                let hash = visitor_hash(&salt, property.id, ip, ctx.user_agent);
                (ids::person_id_for_cookieless(property.id, day, hash), hash)
            } else if !user_id.is_empty() {
                (ids::person_id_for_user(&property.namespace, &user_id), 0)
            } else {
                (
                    ids::person_id_for_anonymous(&property.namespace, &anonymous_id),
                    0,
                )
            };

            // The registry check (PA-FR-09, PA-FR-10): the stamp, the drops and the `pii` rules
            // work on the message's own properties, before the edge adds any of its own.
            let mut props: Map<String, Value> = n.properties.clone();
            let schema = registry::check(
                registry::registry_of(ctx.snapshot, &property.namespace),
                &property.namespace,
                &n.event,
                &mut props,
                ctx.received_at,
                self.pii_pepper.as_deref(),
            );
            out.schema.record(&schema);
            if let Some(reason) = schema.drop {
                out.drop_one(reason);
                continue;
            }

            // Properties: message properties, group traits, flags; redacted and bounded.
            if n.kind == MessageType::Group && !n.traits.is_empty() {
                props.insert("traits".to_owned(), Value::Object(n.traits.clone()));
            }
            if n.debug {
                props.insert("$debug".to_owned(), Value::Bool(true));
            }
            if form {
                props.insert(
                    "$consent_basis".to_owned(),
                    Value::String("form".to_owned()),
                );
            }
            if !n.campaign.referral.is_empty() {
                props.insert(
                    "$ref".to_owned(),
                    Value::String(n.campaign.referral.clone()),
                );
            }
            let mut props = Value::Object(props);
            redactions.value(&mut props);
            let properties = json_text(&props);
            if properties.len() > MAX_PROPERTIES_BYTES {
                out.rejected.push(Rejection {
                    index: n.index,
                    message_id: n.client_message_id.clone(),
                    reason: RejectReason::PropertiesTooLarge,
                });
                continue;
            }
            out.params_removed += n.removed_params.len() as u64;

            let referrer_class = self
                .enricher
                .referrers()
                .classify(&n.page.referrer, &property.hosts);
            let referrer = if n.page.referrer.is_empty() {
                String::new()
            } else {
                redactions.url(&n.page.referrer)
            };
            let path = redactions.text(&privacy::truncate_path(&n.page.path));
            let host = redactions.text(&n.page.host);
            let url_query = redactions.text(&n.page.query);

            let environment = match find_host(&property.hosts, &n.page.host) {
                Some(HostEntry { environment, .. }) if browser && !n.page.host.is_empty() => {
                    environment.clone()
                }
                _ => n
                    .environment
                    .clone()
                    .unwrap_or_else(|| "production".to_owned()),
            };

            let verdict = if browser {
                self.enricher.bots().verdict(
                    n.webdriver,
                    ctx.user_agent,
                    ctx.client_ip,
                    location.asn,
                )
            } else {
                None
            };
            let exempt = analytics == enums::CONSENT_EXEMPT;
            let ad = |v: i8| if exempt { enums::CONSENT_UNKNOWN } else { v };
            let id_mode_code = if !browser {
                enums::ID_MODE_SERVER
            } else if final_mode == IdMode::Cookieless {
                enums::ID_MODE_COOKIELESS
            } else {
                enums::ID_MODE_COOKIE
            };
            let session = if browser && final_mode == IdMode::Cookie && !form {
                session_id.clone().unwrap_or_default()
            } else {
                String::new()
            };
            let empty = Default::default();
            let ua_info = ua.as_deref().unwrap_or(&empty);

            let row = EventRow {
                uuid: n.uuid,
                property_id: property.id,
                namespace: property.namespace.clone(),
                event: n.event.clone(),
                timestamp: millis(n.timestamp),
                received_at: millis(ctx.received_at),
                batch_id: ctx.batch_id,
                source: n.source,
                environment,
                anonymous_id: anonymous_id.clone(),
                user_id: user_id.clone(),
                person_id,
                account_id: n.account_id.clone(),
                session_id: session,
                visitor_hash: hash,
                id_mode: id_mode_code,
                consent_analytics: analytics,
                consent_ad_storage: ad(n.consent.ad_storage),
                consent_ad_user_data: ad(n.consent.ad_user_data),
                consent_ad_personalization: ad(n.consent.ad_personalization),
                host,
                path: path.clone(),
                url_query,
                referrer,
                referrer_domain: referrer_class.domain,
                referrer_class: referrer_class.class.to_owned(),
                utm_source: redactions.text(&n.campaign.utm_source),
                utm_medium: redactions.text(&n.campaign.utm_medium),
                utm_campaign: redactions.text(&n.campaign.utm_campaign),
                utm_term: redactions.text(&n.campaign.utm_term),
                utm_content: redactions.text(&n.campaign.utm_content),
                click_id_type: redactions.text(&n.campaign.click_id_type),
                click_id: redactions.text(&n.campaign.click_id),
                country: country_bytes(location.country.as_deref()),
                region: location.region.clone(),
                city: location.city.clone(),
                asn: location.asn,
                browser: ua_info.browser.clone(),
                browser_version: ua_info.browser_version.clone(),
                os: ua_info.os.clone(),
                device_type: ua_info.device_type.clone(),
                screen_width: n.screen_width,
                locale: n.locale.clone(),
                app_version: n.app_version.clone(),
                lib: n.lib.clone(),
                lib_version: n.lib_version.clone(),
                is_bot: u8::from(verdict.is_some()),
                bot_reason: verdict.map(|v| v.as_str().to_owned()).unwrap_or_default(),
                is_internal: u8::from(is_internal),
                schema_status: schema.status,
                schema_reason: schema.reason,
                properties,
            };

            // Identify traits go to the PII queue, never to the event.
            if n.kind == MessageType::Identify && !n.traits.is_empty() && !exempt {
                out.identify_rows.push(IdentifyPiiRow {
                    namespace: property.namespace.clone(),
                    person_id,
                    user_id: user_id.clone(),
                    anonymous_id: anonymous_id.clone(),
                    traits: json_text(&Value::Object(n.traits.clone())),
                    received_at: millis(ctx.received_at),
                    uuid: n.uuid,
                    batch_id: ctx.batch_id,
                });
            }

            // Forwarding context: a goal match and a granted ad_user_data on a stored,
            // identified (not exempt) event.
            let identified = matches!(
                analytics,
                enums::CONSENT_GRANTED | enums::CONSENT_NOT_REQUIRED
            );
            if browser
                && identified
                && n.consent.ad_user_data == enums::CONSENT_GRANTED
                && forward::matches_goal(
                    &ctx.snapshot.forward_goals,
                    property.id,
                    &n.event,
                    &n.page.path,
                )
            {
                out.forward_rows.push(ForwardContextRow {
                    uuid: n.uuid,
                    property_id: property.id,
                    user_agent: ctx.user_agent.to_owned(),
                });
            }
            out.events.push(row);
        }

        redactions.merge_into(&mut out.pii_redactions);
        out
    }

    fn consent_record(
        &self,
        ctx: &RequestContext<'_>,
        n: &Normalised,
        region: Option<&Region>,
        location: &Location,
        tz: &jiff::tz::TimeZone,
    ) -> ConsentRecordRow {
        let props = &n.properties;
        let text = |key: &str| {
            props
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let anonymous_id = clean_id(&n.anonymous_id);
        let visitor = if anonymous_id.is_empty() && ctx.endpoint == Endpoint::Browser {
            ctx.client_ip
                .zip(find_salt(
                    ctx.snapshot,
                    ctx.property.id,
                    local_day(n.timestamp, tz),
                ))
                .map_or(0, |(ip, salt)| {
                    visitor_hash(&salt, ctx.property.id, ip, ctx.user_agent)
                })
        } else {
            0
        };
        let (region_name, mode) = match region {
            Some(r) => (
                if r.key == "default" || r.key == consent::UNKNOWN {
                    location.country.clone().unwrap_or_else(|| "ZZ".to_owned())
                } else {
                    r.key.clone()
                },
                r.mode.as_str().to_owned(),
            ),
            None => (String::new(), text("mode")),
        };
        let signal = |key: &str| {
            props
                .get(key)
                .filter(|v| v.is_object())
                .map_or_else(|| "{}".to_owned(), json_text)
        };
        let banner = {
            let cmp = text("cmp_version");
            if cmp.is_empty() {
                text("banner_version")
            } else {
                cmp
            }
        };
        ConsentRecordRow {
            property_id: ctx.property.id,
            anonymous_id,
            visitor_hash: visitor,
            region: region_name,
            mode,
            policy_version: props
                .get("policy_version")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(ctx.property.consent_policy.version),
            signals_before: signal("previous"),
            signals_after: signal("current"),
            source: text("source"),
            banner_version: banner,
            timestamp: millis(n.timestamp),
            uuid: n.uuid,
            batch_id: ctx.batch_id,
        }
    }
}

/// Re-exports for the HTTP layer.
pub use cookies::SetCookie as Cookie;
