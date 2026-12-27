//! Fictional development data through the same service as real callers: marketing campaigns from
//! the mockup, with owners, dates, channels and one tracked link. Every step is idempotent: a
//! campaign whose slug exists is left alone, so a second run changes nothing. Destinations use
//! `.example` domains.

use serde_json::{Value, json};
use wrapt_campaigns_api::{CampaignsError, LifecycleCommand, NewTrackedLink};
use wrapt_core::Ctx;

use crate::{CampaignsDeps, service};

struct Seed {
    name: &'static str,
    slug: &'static str,
    kind: &'static str,
    /// `maya` or `tom`.
    owner: &'static str,
    start: &'static str,
    end: &'static str,
    channels: &'static [&'static str],
    audience: &'static str,
    /// Plan the campaign after creating it.
    plan: bool,
}

const CAMPAIGNS: [Seed; 5] = [
    Seed {
        name: "Thought leadership: dev-tool bloggers",
        slug: "dev-tool-bloggers",
        kind: "thought_leadership",
        owner: "maya",
        start: "2026-09-28",
        end: "2026-12-18",
        channels: &["blog", "linkedin"],
        audience: "Engineering managers who read developer-tool blogs",
        plan: true,
    },
    Seed {
        name: "LinkedIn ads: pilot program",
        slug: "linkedin-pilot-ads",
        kind: "paid_ads",
        owner: "maya",
        start: "2026-10-06",
        end: "2026-11-20",
        channels: &["linkedin"],
        audience: "Heads of engineering at companies of 200 to 2000 people",
        plan: true,
    },
    Seed {
        name: "Webinar: Reports without spreadsheets",
        slug: "reports-webinar",
        kind: "webinar",
        owner: "maya",
        start: "2026-10-12",
        end: "2026-11-05",
        channels: &["email", "linkedin"],
        audience: "Teams that report by hand",
        plan: true,
    },
    Seed {
        name: "Berlin meetup: reporting night",
        slug: "berlin-meetup",
        kind: "event",
        owner: "tom",
        start: "2026-11-12",
        end: "2026-11-13",
        channels: &["event"],
        audience: "Developers in the Berlin area",
        plan: false,
    },
    Seed {
        name: "Cold outreach: engineering managers",
        slug: "cold-outreach-managers",
        kind: "outreach",
        owner: "tom",
        start: "2026-10-01",
        end: "2026-12-01",
        channels: &["email"],
        audience: "Engineering managers at fictional target accounts",
        plan: false,
    },
];

/// Seeds the campaigns as the caller (a development administrator).
///
/// # Errors
/// A service failure other than "the slug is taken", which means an earlier run made it.
pub async fn seed(deps: &CampaignsDeps, cx: &Ctx) -> Result<(), CampaignsError> {
    let campaigns = service(deps.clone());
    let maya = cx.principal().user_id;
    let tom = deps
        .identity
        .users_by_handle(&["tom"])
        .await
        .map_err(|_| CampaignsError::Unavailable)?
        .get("tom")
        .copied()
        .unwrap_or(maya);
    for (index, c) in CAMPAIGNS.iter().enumerate() {
        let owner = if c.owner == "tom" { tom } else { maya };
        let body: Value = json!({
            "name": c.name, "slug": c.slug, "type": c.kind, "owner": owner,
            "start": c.start, "end": c.end, "channels": c.channels, "audience": c.audience,
        });
        let input = serde_json::from_value(body).map_err(|_| CampaignsError::Unavailable)?;
        let made = match campaigns.create(cx, input).await {
            Ok(made) => made,
            // An earlier run made it.
            Err(CampaignsError::SlugTaken) => continue,
            Err(e) => return Err(e),
        };
        if index == 0 {
            // One tracked link, so the UTM list has something to show.
            let link: NewTrackedLink = serde_json::from_value(json!({
                "destination_url": "https://toucan.example/signup",
                "utm_source": "blog", "utm_medium": "referral", "channel": "blog",
                "placement": "Guest post"
            }))
            .map_err(|_| CampaignsError::Unavailable)?;
            campaigns.add_link(cx, &made.key, link).await?;
        }
        if c.plan {
            campaigns
                .act(cx, &made.key, LifecycleCommand::Plan, None)
                .await?;
        }
    }
    Ok(())
}
