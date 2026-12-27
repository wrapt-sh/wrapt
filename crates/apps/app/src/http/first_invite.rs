//! The first-invite checklist (OV5d, ADR-0125 section 7): `GET /admin/first-invite`, and the
//! computation the first `POST /admin/invites` is gated on.
//!
//! The checklist is computed on every call and never stored. It reads identity (account, sign-in
//! methods, sign-up mode, the pending phase), threads through its `-api` surface (runner
//! profiles, who pays) and the mail handle; the address comes from the configured public origin.
//! Items 1 to 5 are required; mail is optional and never blocks.

use std::net::{Ipv4Addr, Ipv6Addr};

use axum::extract::State;
use serde::Serialize;
use url::{Host, Url};
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_core::Problem;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_identity::{Identity, SignupMode};
use wrapt_mail::Mail;
use wrapt_threads::LateThreads;
use wrapt_threads_api::{AiPayerChoice, RunnerProfile};

/// What the address item says while Wrapt is on a machine others cannot reach.
const MOVE_FIRST: &str = "Move Wrapt to a server first";
/// The line under the address item's Move Wrapt link (mockup `fiChecklist`, ADR-0130 section 12).
const MOVE_NOTE: &str = "Wrapt answers only on this computer or your home network. Move it to a \
                         server with a public address; a free wrapt.sh name comes later.";

/// What the checklist reads.
#[derive(Clone)]
pub(crate) struct FirstInviteDeps {
    pub(crate) identity: Identity,
    pub(crate) mail: Mail,
    pub(crate) threads: LateThreads,
}

/// The checklist route.
pub(crate) fn routes(deps: FirstInviteDeps) -> ApiRouter {
    let api = ApiRouter::<FirstInviteDeps>::new().routes(routes!(first_invite_get));
    ApiRouter::new().nest("/api/v1", api).with_state(deps)
}

// ------------------------------------------------------------------------------ wire shapes

/// Whether the first invite is still ahead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FirstInvitePhase {
    /// No invite was made and at most one person is active: the gate applies.
    Pending,
    /// The instance has invited or has several people: informational only.
    Done,
}

/// One checklist item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FirstInviteItemId {
    /// The owner has a real account.
    Account,
    /// Wrapt answers at a public HTTPS address.
    Address,
    /// A way for an invited person to sign in.
    Signin,
    /// What a second person changes for the runners.
    Runners,
    /// Who pays for AI.
    Ai,
    /// Mail delivery (optional).
    Mail,
}

/// How an item stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FirstInviteItemState {
    /// Done.
    Green,
    /// The admin can fix it.
    Attention,
    /// Needs a bigger step than a setting first, such as moving Wrapt to a server.
    Blocked,
    /// Optional and unset.
    Off,
}

/// One enabled runner and what changes when a second person is active.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FirstInviteRunner {
    /// The runner's name.
    pub name: String,
    /// `docker`, `k8s`, `host` and so on.
    pub kind: String,
    /// The kind in words, such as `Managed local runner` or `Shared daemon`.
    pub kind_label: String,
    /// Whether new threads may start on it.
    pub enabled: bool,
    /// Whether an administrator acknowledged the shared-backend risk.
    pub acknowledged: bool,
    /// What changes for this runner.
    pub effect: String,
}

/// Where the admin goes to fix an item.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FirstInviteLink {
    /// The app route.
    pub to: String,
    /// Whether the link cannot be followed yet.
    pub disabled: bool,
    /// A line shown with the link: why it is disabled, or what following it does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One row of the checklist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FirstInviteItem {
    /// Which item.
    pub id: FirstInviteItemId,
    /// Whether the first invite waits for it.
    pub required: bool,
    /// How it stands.
    pub state: FirstInviteItemState,
    /// What the admin reads.
    pub detail: String,
    /// What is missing, by name; empty when nothing is.
    pub missing: Vec<String>,
    /// The enabled runners; only on the `runners` item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runners: Option<Vec<FirstInviteRunner>>,
    /// Where to fix it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<FirstInviteLink>,
}

/// The first-invite checklist.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct FirstInviteChecklist {
    /// `pending` until the first invite is made or a second person is active.
    pub phase: FirstInvitePhase,
    /// Whether every required item is green.
    pub ready: bool,
    /// The six items, in order.
    pub items: Vec<FirstInviteItem>,
}

impl FirstInviteItem {
    fn new(
        id: FirstInviteItemId,
        required: bool,
        state: FirstInviteItemState,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id,
            required,
            state,
            detail: detail.into(),
            missing: Vec::new(),
            runners: None,
            link: None,
        }
    }

    fn link(mut self, to: &str) -> Self {
        self.link = Some(FirstInviteLink {
            to: to.to_owned(),
            disabled: false,
            note: None,
        });
        self
    }

    fn missing(mut self, what: impl Into<String>) -> Self {
        self.missing.push(what.into());
        self
    }

    /// Whether this item stops the first invite.
    pub(crate) fn blocks(&self) -> bool {
        self.required && self.state != FirstInviteItemState::Green
    }
}

// ------------------------------------------------------------------------------ the address

/// Whether `host` can only be reached from the same machine or network: a loopback, private,
/// link-local, unique-local, CGNAT or otherwise non-global IP literal, a single-label name, or a
/// name under a local-only suffix.
fn is_local_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => local_v4(*ip),
        Host::Ipv6(ip) => local_v6(*ip),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            if !name.contains('.') {
                return true;
            }
            const LOCAL_SUFFIXES: [&str; 9] = [
                "local",
                "localhost",
                "internal",
                "lan",
                "home.arpa",
                "test",
                "localdomain",
                "home",
                "intranet",
            ];
            LOCAL_SUFFIXES
                .iter()
                .any(|suffix| name == *suffix || name.ends_with(&format!(".{suffix}")))
        }
    }
}

fn local_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_documentation()
        || a == 0
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 240
}

fn local_v6(ip: Ipv6Addr) -> bool {
    let first = ip.segments()[0];
    if let Some(v4) = ip.to_ipv4_mapped() {
        return local_v4(v4);
    }
    ip.is_loopback()
        || ip.is_unspecified()
        || (first & 0xfe00) == 0xfc00
        || (first & 0xffc0) == 0xfe80
        || (first == 0x2001 && ip.segments()[1] == 0x0db8)
}

/// The address item for the configured public origin. Green only for an `https` origin whose host
/// others can reach; a local host is blocked (never faked green); a public `http` origin needs
/// HTTPS.
pub(crate) fn address_item(origin: &Url) -> FirstInviteItem {
    use FirstInviteItemId::Address;
    use FirstInviteItemState::{Attention, Blocked, Green};
    let local = origin.host().is_none_or(|h| is_local_host(&h));
    let shown = origin.as_str().trim_end_matches('/');
    if local {
        let mut item = FirstInviteItem::new(Address, true, Blocked, MOVE_FIRST)
            .missing("A public HTTPS address");
        // Move exists (ADR-0130 finding 3): the row opens Settings, Move Wrapt.
        item.link = Some(FirstInviteLink {
            to: "/settings/move".to_owned(),
            disabled: false,
            note: Some(MOVE_NOTE.to_owned()),
        });
        return item;
    }
    if origin.scheme() != "https" {
        return FirstInviteItem::new(
            Address,
            true,
            Attention,
            format!("Wrapt answers at {shown}, which needs HTTPS."),
        )
        .missing("HTTPS");
    }
    FirstInviteItem::new(Address, true, Green, format!("Wrapt answers at {shown}."))
}

// ------------------------------------------------------------------------------ the items

/// The account item. `who` is the signed-in admin's display name and email, absent in local mode.
fn account_item(who: Option<(&str, &str)>) -> FirstInviteItem {
    use FirstInviteItemId::Account;
    use FirstInviteItemState::{Attention, Green};
    match who {
        None => FirstInviteItem::new(Account, true, Attention, "Create your account")
            .missing("An account with your own address and password"),
        Some((name, email)) => FirstInviteItem::new(
            Account,
            true,
            Green,
            format!("You are signed in as {name} ({email})."),
        ),
    }
}

async fn signin_item(identity: &Identity, cx: &Ctx) -> Result<FirstInviteItem, ApiError> {
    use FirstInviteItemId::Signin;
    use FirstInviteItemState::{Attention, Green};
    let methods = identity.invite_methods().await?;
    let mode = identity.get_signup_policy(cx).await?.mode;
    let mode = match mode {
        SignupMode::Invite => "sign-up by invitation only",
        SignupMode::Domain => "sign-up for listed domains",
        SignupMode::Approval => "sign-up by request, approved by an admin",
        SignupMode::Closed => "sign-up closed, invitations only",
    };
    if methods.is_empty() {
        return Ok(FirstInviteItem::new(
            Signin,
            true,
            Attention,
            format!(
                "No sign-in method works for other people yet. Turn on a password or an OIDC \
                 provider such as Google ({mode})."
            ),
        )
        .missing("A password or an OIDC provider")
        .link("/admin/signin"));
    }
    let names: Vec<&str> = methods.iter().map(|m| m.display_name.as_str()).collect();
    Ok(FirstInviteItem::new(
        Signin,
        true,
        Green,
        format!("{}, {mode}.", names.join(" and ")),
    )
    .link("/admin/signin"))
}

fn runner_effect(threads: &LateThreads, profile: &RunnerProfile) -> String {
    if threads.is_managed_local(profile) {
        "stops taking threads once a second person is active".to_owned()
    } else if profile.cross_thread == "shared" && !profile.acknowledged {
        "needs your acknowledgement that every active person's threads run on it".to_owned()
    } else if profile.cross_thread == "shared" {
        "acknowledged".to_owned()
    } else {
        "each person's threads stay separate".to_owned()
    }
}

/// The runner's kind in words, never the raw kind.
fn runner_kind_label(threads: &LateThreads, profile: &RunnerProfile) -> String {
    if threads.is_managed_local(profile) {
        return "Managed local runner".to_owned();
    }
    match (profile.kind.as_str(), profile.cross_thread == "shared") {
        ("docker", true) => "Shared daemon".to_owned(),
        ("docker", false) => "Docker runner".to_owned(),
        ("host", _) => "Host runner".to_owned(),
        ("k8s", _) => "Kubernetes runner".to_owned(),
        (other, _) => format!("{} runner", other.replace(['-', '_'], " ")),
    }
}

/// "One runner is set up." / "Two runners are set up." / "12 runners are set up."
fn runners_intro(count: usize) -> String {
    const WORDS: [&str; 10] = [
        "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
    ];
    let n = match count.checked_sub(1).and_then(|i| WORDS.get(i)) {
        Some(word) => (*word).to_owned(),
        None => count.to_string(),
    };
    let (noun, verb) = if count == 1 {
        ("runner", "is")
    } else {
        ("runners", "are")
    };
    format!("{n} {noun} {verb} set up. Check what changes when a second person becomes active.")
}

async fn runners_item(threads: &LateThreads, cx: &Ctx) -> Result<FirstInviteItem, ApiError> {
    use FirstInviteItemId::Runners;
    use FirstInviteItemState::{Attention, Green};
    let Some(admin) = threads.runner_admin() else {
        return Ok(FirstInviteItem::new(
            Runners,
            false,
            Green,
            "Threads is not running here, so there are no runners.",
        ));
    };
    if !threads.is_enabled(cx) {
        // The kill switch is off: no runner takes threads, so there is nothing to acknowledge.
        return Ok(FirstInviteItem::new(
            Runners,
            false,
            Green,
            "Threads is off; no runner is in use.",
        ));
    }
    let list = admin.list_runners(cx).await?;
    let enabled: Vec<&RunnerProfile> = list.items.iter().filter(|p| p.enabled).collect();
    let rows: Vec<FirstInviteRunner> = enabled
        .iter()
        .map(|p| FirstInviteRunner {
            name: p.name.clone(),
            kind: p.kind.clone(),
            kind_label: runner_kind_label(threads, p),
            enabled: p.enabled,
            acknowledged: p.acknowledged,
            effect: runner_effect(threads, p),
        })
        .collect();
    let needs: Vec<String> = enabled
        .iter()
        .filter(|p| !threads.is_managed_local(p) && p.cross_thread == "shared" && !p.acknowledged)
        .map(|p| p.name.clone())
        .collect();
    let has_default = list
        .instance_default
        .as_deref()
        .is_some_and(|name| enabled.iter().any(|p| p.name == name));
    let mut item = if !needs.is_empty() {
        let mut item = FirstInviteItem::new(Runners, false, Attention, runners_intro(rows.len()))
            .link("/admin/threads.runners");
        item.missing = needs;
        item
    } else if !has_default {
        // Not required: threads wait for a runner, and the first invite goes out.
        FirstInviteItem::new(
            Runners,
            false,
            Attention,
            "No default runner is chosen yet, so no thread can start.",
        )
        .link("/admin/threads.runners")
    } else {
        FirstInviteItem::new(
            Runners,
            false,
            Green,
            "Every shared runner is acknowledged.",
        )
        .link("/admin/threads.runners")
    };
    item.runners = Some(rows);
    Ok(item)
}

async fn ai_item(threads: &LateThreads, cx: &Ctx) -> Result<FirstInviteItem, ApiError> {
    use FirstInviteItemId::Ai;
    use FirstInviteItemState::{Attention, Green};
    let Some(pool) = threads.seat_pool() else {
        return Ok(FirstInviteItem::new(
            Ai,
            true,
            Green,
            "Threads is not running here, so nobody pays for AI.",
        ));
    };
    // While Threads is off the stored choice is still read (and still required).
    let view = if threads.is_enabled(cx) {
        pool.ai_payer(cx).await?
    } else {
        match threads.ai_payer_stored(cx).await {
            Some(Ok(view)) => view,
            Some(Err(wrapt_threads_api::ThreadsError::Disabled)) | None => {
                return Ok(FirstInviteItem::new(
                    Ai,
                    true,
                    Attention,
                    "Threads is off, so the choice of who pays cannot be read.",
                )
                .missing("A choice of who pays"));
            }
            Some(Err(e)) => return Err(e.into()),
        }
    };
    let Some(choice) = view.choice else {
        return Ok(FirstInviteItem::new(
            Ai,
            true,
            Attention,
            "Choose who pays for the AI accounts threads run on.",
        )
        .missing("A choice of who pays"));
    };
    let label = match choice {
        AiPayerChoice::CompanyAccount => "Company account",
        AiPayerChoice::PooledSeats => "Pooled seats",
        AiPayerChoice::BringYourOwn => "Everyone brings their own",
    };
    let by = view
        .chosen_by
        .map(|name| format!(", chosen by {name}"))
        .unwrap_or_default();
    Ok(FirstInviteItem::new(
        Ai,
        true,
        Green,
        format!("{label}{by}."),
    ))
}

fn mail_item(on: bool) -> FirstInviteItem {
    use FirstInviteItemId::Mail;
    use FirstInviteItemState::{Green, Off};
    if on {
        FirstInviteItem::new(
            Mail,
            false,
            Green,
            "Mail is set up: invites go out by email.",
        )
    } else {
        FirstInviteItem::new(
            Mail,
            false,
            Off,
            "Without mail you copy each invite link and send it yourself.",
        )
        .link("/admin/email")
    }
}

/// Computes the checklist for an admin. Identity refuses anyone else.
pub(crate) async fn compute(
    deps: &FirstInviteDeps,
    cx: &Ctx,
    origin: &Url,
) -> Result<FirstInviteChecklist, ApiError> {
    let pending = deps.identity.first_invite_pending(cx).await?;
    let local = deps.identity.instance().local_mode().await?.is_some();
    let me = if local {
        None
    } else {
        Some(deps.identity.me(cx).await?.user)
    };
    let items = vec![
        account_item(
            me.as_ref()
                .map(|u| (u.display_name.as_str(), u.email.as_str())),
        ),
        address_item(origin),
        signin_item(&deps.identity, cx).await?,
        runners_item(&deps.threads, cx).await?,
        ai_item(&deps.threads, cx).await?,
        mail_item(deps.mail.is_enabled()),
    ];
    let ready = items.iter().all(|i| !i.blocks());
    Ok(FirstInviteChecklist {
        phase: if pending {
            FirstInvitePhase::Pending
        } else {
            FirstInvitePhase::Done
        },
        ready,
        items,
    })
}

impl FirstInviteDeps {
    /// The origin the checklist judges: the configured public origin.
    pub(crate) fn origin(&self) -> Url {
        self.identity.config().public_origin.clone()
    }
}

// ------------------------------------------------------------------------------ handler

/// The first-invite checklist (admin): what must be green before the first invite goes out.
#[utoipa::path(
    get,
    path = "/admin/first-invite",
    operation_id = "admin_first_invite_get",
    tag = "platform",
    responses(
        (status = 200, description = "The checklist", body = FirstInviteChecklist),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Not an admin", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn first_invite_get(
    State(deps): State<FirstInviteDeps>,
    cx: Ctx,
) -> Result<Json<FirstInviteChecklist>, ApiError> {
    let origin = deps.origin();
    Ok(Json(compute(&deps, &cx, &origin).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(origin: &str) -> FirstInviteItemState {
        address_item(&Url::parse(origin).unwrap()).state
    }

    #[test]
    fn local_addresses_are_never_green() {
        for origin in [
            "https://localhost",
            "https://127.0.0.1",
            "https://[::1]",
            "https://192.168.1.20",
            "https://10.0.0.5",
            "https://172.16.4.4",
            "https://[fd00::1]",
            "https://[fe80::1]",
            "https://169.254.1.1",
            "https://100.64.0.1",
            "https://wrapt",
            "https://box.local",
            "https://host.internal",
            "https://nas.lan",
            "https://router.home.arpa",
            "https://wrapt.test",
            "http://192.168.1.20",
        ] {
            assert_eq!(state(origin), FirstInviteItemState::Blocked, "{origin}");
            assert_eq!(
                address_item(&Url::parse(origin).unwrap()).detail,
                MOVE_FIRST,
                "{origin}"
            );
        }
    }

    /// ADR-0130 finding 3 and section 12, mockup `fiChecklist`: Move exists, so a local address's
    /// row opens Settings → Move Wrapt instead of saying it is coming soon.
    #[test]
    fn a_local_address_opens_move() {
        for origin in [
            "https://localhost",
            "http://192.168.1.20",
            "https://box.local",
        ] {
            let item = address_item(&Url::parse(origin).unwrap());
            let link = item.link.expect("a link to Move");
            assert_eq!(link.to, "/settings/move", "{origin}");
            assert!(!link.disabled, "{origin}: Move can be opened");
            assert_eq!(
                link.note.as_deref(),
                Some(
                    "Wrapt answers only on this computer or your home network. Move it to a \
                     server with a public address; a free wrapt.sh name comes later."
                ),
                "{origin}"
            );
            assert_eq!(item.missing, ["A public HTTPS address"], "{origin}");
        }
        assert!(
            address_item(&Url::parse("https://wrapt.example").unwrap())
                .link
                .is_none()
        );
    }

    #[test]
    fn a_public_name_is_green_over_https_and_needs_https_otherwise() {
        assert_eq!(state("https://wrapt.example"), FirstInviteItemState::Green);
        assert_eq!(
            state("https://work.acme.example:8443"),
            FirstInviteItemState::Green
        );
        assert_eq!(
            state("http://wrapt.example"),
            FirstInviteItemState::Attention
        );
    }
}
