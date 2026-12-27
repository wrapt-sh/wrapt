//! The bot verdict (plan DT3 D8). First match wins: the tracker's `webdriver` hint, the vendored
//! `isbot` patterns (Unlicense), the vendored AI-crawler list, published crawler ranges when
//! `[collect.bots] crawler_ranges` names a file, and the vendored datacenter-ASN list. Bots are
//! stored with `is_bot = 1` and the reason.

use std::collections::HashSet;
use std::net::IpAddr;
use std::path::Path;

use ipnet::IpNet;
use regex::RegexBuilder;

const ISBOT: &str = include_str!("../../data/isbot/patterns.json");
const AI_CRAWLERS: &str = include_str!("../../data/ai_crawlers/user_agents.txt");
const DATACENTER_ASNS: &str = include_str!("../../data/datacenter_asns/asns.txt");

/// Why an event is a bot's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotReason {
    /// The browser reports `navigator.webdriver`.
    Webdriver,
    /// The user agent matches an `isbot` pattern.
    Isbot,
    /// The user agent names an AI crawler.
    AiCrawler,
    /// The address is in a published crawler range.
    CrawlerRange,
    /// The address belongs to a datacenter network.
    Datacenter,
}

impl BotReason {
    /// The value of `bot_reason`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Webdriver => "webdriver",
            Self::Isbot => "isbot",
            Self::AiCrawler => "ai_crawler",
            Self::CrawlerRange => "crawler_range",
            Self::Datacenter => "datacenter",
        }
    }
}

/// The detector.
pub struct Bots {
    plain: regex::Regex,
    fancy: Vec<fancy_regex::Regex>,
    ai: Vec<String>,
    ranges: Vec<IpNet>,
    asns: HashSet<u32>,
}

/// The vendored data did not compile, or a configured file is unreadable.
#[derive(Debug, thiserror::Error)]
pub enum BotsError {
    /// A pattern does not compile.
    #[error("bot pattern invalid: {0}")]
    Pattern(String),
    /// The crawler-range file cannot be read.
    #[error("crawler range file {path}: {message}")]
    Ranges {
        /// The file.
        path: String,
        /// What went wrong.
        message: String,
    },
}

fn data_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

/// Parses a list of CIDR ranges, one per line (`#` comments).
///
/// # Errors
/// A line that is not a CIDR range.
pub fn parse_ranges(text: &str) -> Result<Vec<IpNet>, String> {
    data_lines(text)
        .map(|l| {
            let first = l.split_whitespace().next().unwrap_or(l);
            first.parse().map_err(|e| format!("{first}: {e}"))
        })
        .collect()
}

impl Bots {
    /// Compiles the vendored lists; `crawler_ranges` optionally names a file of CIDR ranges.
    ///
    /// # Errors
    /// [`BotsError`] for an invalid pattern or an unreadable range file.
    pub fn new(crawler_ranges: Option<&Path>) -> Result<Self, BotsError> {
        let patterns: Vec<String> =
            serde_json::from_str(ISBOT).map_err(|e| BotsError::Pattern(e.to_string()))?;
        // isbot's patterns are JavaScript regular expressions: a `-` right after a class escape
        // (`[\w\d-.]`) is a literal there and an error in Rust's `regex`.
        let class_dash = regex::Regex::new(r"(\\[wdsWDS])-([^\]])")
            .map_err(|e| BotsError::Pattern(e.to_string()))?;
        let patterns: Vec<String> = patterns
            .into_iter()
            .map(|p| class_dash.replace_all(&p, r"$1\-$2").into_owned())
            .collect();
        // Lookaround needs fancy-regex; every other pattern joins one `regex` alternation.
        let (fancy_src, plain_src): (Vec<_>, Vec<_>) = patterns
            .into_iter()
            .partition(|p| p.contains("(?<") || p.contains("(?!") || p.contains("(?="));
        let plain = RegexBuilder::new(
            &plain_src
                .iter()
                .map(|p| format!("(?:{p})"))
                .collect::<Vec<_>>()
                .join("|"),
        )
        .case_insensitive(true)
        .size_limit(64 << 20)
        .build()
        .map_err(|e| BotsError::Pattern(e.to_string()))?;
        let fancy = fancy_src
            .iter()
            .map(|p| {
                fancy_regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .build()
                    .map_err(|e| BotsError::Pattern(e.to_string()))
            })
            .collect::<Result<_, _>>()?;
        let ai = data_lines(AI_CRAWLERS)
            .map(str::to_ascii_lowercase)
            .collect();
        let asns = data_lines(DATACENTER_ASNS)
            .filter_map(|l| {
                l.split_whitespace()
                    .next()?
                    .trim_start_matches("AS")
                    .parse()
                    .ok()
            })
            .collect();
        let ranges = match crawler_ranges {
            None => Vec::new(),
            Some(path) => {
                let err = |message: String| BotsError::Ranges {
                    path: path.display().to_string(),
                    message,
                };
                let text = std::fs::read_to_string(path).map_err(|e| err(e.to_string()))?;
                parse_ranges(&text).map_err(err)?
            }
        };
        Ok(Self {
            plain,
            fancy,
            ai,
            ranges,
            asns,
        })
    }

    /// Replaces the datacenter ASN list (tests use documentation ASNs).
    #[must_use]
    pub fn with_datacenter_asns(mut self, asns: impl IntoIterator<Item = u32>) -> Self {
        self.asns = asns.into_iter().collect();
        self
    }

    /// Adds crawler ranges.
    #[must_use]
    pub fn with_crawler_ranges(mut self, ranges: Vec<IpNet>) -> Self {
        self.ranges = ranges;
        self
    }

    fn isbot(&self, ua: &str) -> bool {
        self.plain.is_match(ua) || self.fancy.iter().any(|r| r.is_match(ua).unwrap_or(false))
    }

    /// The verdict for one event: `None` when it looks like a person.
    #[must_use]
    pub fn verdict(
        &self,
        webdriver: bool,
        user_agent: &str,
        ip: Option<IpAddr>,
        asn: u32,
    ) -> Option<BotReason> {
        if webdriver {
            return Some(BotReason::Webdriver);
        }
        if !user_agent.is_empty() && self.isbot(user_agent) {
            return Some(BotReason::Isbot);
        }
        let lower = user_agent.to_ascii_lowercase();
        if self.ai.iter().any(|token| lower.contains(token.as_str())) {
            return Some(BotReason::AiCrawler);
        }
        if ip.is_some_and(|ip| self.ranges.iter().any(|net| net.contains(&ip))) {
            return Some(BotReason::CrawlerRange);
        }
        if asn != 0 && self.asns.contains(&asn) {
            return Some(BotReason::Datacenter);
        }
        None
    }
}
