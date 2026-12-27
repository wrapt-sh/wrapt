//! `ChannelRuleSet::default_v1().classify` equals DT3b's constant classifier on every signal
//! combination of a generated grid (plan DT5 A4). The SQL renderer keeps using `channels.rs`
//! until group 4 generalises it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_analytics::{ChannelSignals as Old, classify_channel as classify};
use wrapt_analytics_api::{ChannelRuleSet, Signals};

#[test]
fn default_v1_classifies_like_the_constant_rules_on_a_grid() {
    let set = ChannelRuleSet::default_v1();
    let sources = ["", "newsletter"];
    let mediums = [
        "",
        "cpc",
        "CPC",
        "ppc",
        "paid_search",
        "Paid_Search",
        "paid_social",
        "social_paid",
        "display",
        "Banner",
        "cpm",
        "email",
        "EMAIL",
        "affiliate",
        "Affiliate",
        "social",
        "Social",
        "newsletter-x",
    ];
    let campaigns = ["", "spring"];
    let clicks = [
        "",
        "gclid",
        "gbraid",
        "wbraid",
        "msclkid",
        "fbclid",
        "li_fat_id",
        "ttclid",
        "twclid",
        "rdt_cid",
        "GCLID",
        "unknown",
    ];
    let domains = [
        "",
        "chatgpt.com",
        "www.chatgpt.com",
        "Claude.AI",
        "perplexity.ai",
        "gemini.google.com",
        "x.gemini.google.com",
        "copilot.microsoft.com",
        "notchatgpt.com",
        "google.com",
        "blog.example",
        "www.acme.example",
    ];
    let classes = [
        "",
        "search",
        "social",
        "ai_assistant",
        "email",
        "internal",
        "other",
    ];
    let mut checked = 0_u64;
    for source in sources {
        for medium in mediums {
            for campaign in campaigns {
                for click in clicks {
                    for domain in domains {
                        for class in classes {
                            let new = Signals {
                                utm_source: source,
                                utm_medium: medium,
                                utm_campaign: campaign,
                                click_id_type: click,
                                referrer_domain: domain,
                                referrer_class: class,
                            };
                            let old = Old {
                                utm_source: source,
                                utm_medium: medium,
                                utm_campaign: campaign,
                                click_id_type: click,
                                referrer_domain: domain,
                                referrer_class: class,
                            };
                            assert_eq!(set.classify(&new), classify(&old), "{new:?}");
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 50_000);
}

#[test]
fn default_v1_matches_dt3b_cases() {
    let set = ChannelRuleSet::default_v1();
    let s = |medium, click, domain, class| Signals {
        utm_medium: medium,
        click_id_type: click,
        referrer_domain: domain,
        referrer_class: class,
        ..Signals::default()
    };
    for (signals, want) in [
        (s("", "gclid", "", ""), "Paid Search"),
        (s("CPC", "", "", ""), "Paid Search"),
        (s("", "fbclid", "", ""), "Paid Social"),
        (s("banner", "", "", ""), "Display"),
        (s("", "", "mail.example", "email"), "Email"),
        (s("affiliate", "", "", ""), "Affiliates"),
        (s("", "", "chatgpt.com", "other"), "AI Assistants"),
        (s("", "", "google.example", "search"), "Organic Search"),
        (s("social", "", "", ""), "Organic Social"),
        (s("", "", "blog.example", "other"), "Referral"),
        (s("", "", "", ""), "Direct"),
        (s("", "", "www.acme.example", "internal"), "Other"),
        (s("newsletter-x", "", "", ""), "Other"),
    ] {
        assert_eq!(set.classify(&signals), want, "{signals:?}");
    }
}
