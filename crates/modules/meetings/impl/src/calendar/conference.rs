//! Conference detection (ADR-0046 "Conference detection", rules 1 to 5): a pure function from a
//! synced event to the conference it points at. Join URLs are secrets: [`JoinUrl`] prints
//! nothing, and Meetings does not store it (plan G6, "Join URLs").

use std::fmt;

use wrapt_integrations_api::events::GoogleCalendarEvent;

/// The video platform of a conference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Google Meet.
    Meet,
    /// Zoom.
    Zoom,
}

impl Platform {
    /// The value stored in `meeting.platform`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Meet => "meet",
            Self::Zoom => "zoom",
        }
    }
}

/// A join URL. A secret: never in events, logs or `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinUrl(String);

impl JoinUrl {
    /// The URL itself, for the few callers that must join.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for JoinUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JoinUrl(<redacted>)")
    }
}

/// The conference an event points at.
#[derive(Clone, PartialEq, Eq)]
pub struct Conference {
    /// The platform.
    pub platform: Platform,
    /// The identity key: `zoom:<meeting id>`, `zoom:my:<room>` or `meet:<code>`.
    pub key: String,
    url: JoinUrl,
    /// Whether the event names several different conferences (the organiser can switch).
    pub multiple_links: bool,
}

impl Conference {
    /// The join URL (a secret).
    #[must_use]
    pub fn join_url(&self) -> &JoinUrl {
        &self.url
    }
}

impl fmt::Debug for Conference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conference")
            .field("platform", &self.platform)
            .field("multiple_links", &self.multiple_links)
            .finish_non_exhaustive()
    }
}

struct Found {
    platform: Platform,
    key: String,
    url: String,
}

fn is_meet_code(code: &str) -> bool {
    let parts: Vec<&str> = code.split('-').collect();
    parts.len() == 3
        && [3, 4, 3]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_lowercase()))
}

/// Classifies one URL: a Zoom join link, a Google Meet link, or neither.
fn classify(url: &str) -> Option<Found> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.to_lowercase();
    let host = host.split(':').next().unwrap_or("");
    let path_only = path.split(['?', '#']).next().unwrap_or("");
    if host == "zoom.us" || host.ends_with(".zoom.us") {
        let mut segments = path_only.split('/');
        let kind = segments.next()?;
        let id = segments.next().filter(|s| !s.is_empty())?;
        return match kind {
            "j" | "w" if id.bytes().all(|b| b.is_ascii_digit()) => Some(Found {
                platform: Platform::Zoom,
                key: format!("zoom:{id}"),
                url: url.to_owned(),
            }),
            "my" => Some(Found {
                platform: Platform::Zoom,
                key: format!("zoom:my:{}", id.to_lowercase()),
                url: url.to_owned(),
            }),
            _ => None,
        };
    }
    if host == "meet.google.com" {
        let code = path_only.trim_end_matches('/').to_lowercase();
        if is_meet_code(&code) {
            return Some(Found {
                platform: Platform::Meet,
                key: format!("meet:{code}"),
                url: format!("https://meet.google.com/{code}"),
            });
        }
    }
    None
}

/// Every conference link in `text`, in order: tokens that start with `http(s)://`.
fn links_in(text: &str) -> Vec<Found> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')'))
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .map(|t| t.trim_end_matches(['.', ',', ';', ':', '!', '*']))
        .filter_map(classify)
        .collect()
}

/// Strips HTML to text; the target of an anchor is kept as text of its own.
fn strip_html(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let Some(close) = after.find('>') else {
            rest = "";
            break;
        };
        let tag = &after[..=close];
        let lower = tag.to_lowercase();
        if (lower.starts_with("<a ") || lower.starts_with("<a\n"))
            && let Some(at) = lower.find("href")
        {
            let value = tag[at + 4..]
                .trim_start()
                .strip_prefix('=')
                .map(str::trim_start);
            if let Some(v) = value
                && let Some(quote) = v.chars().next().filter(|c| matches!(c, '"' | '\''))
                && let Some(end) = v[1..].find(quote)
            {
                out.push(' ');
                out.push_str(&v[1..=end]);
            }
        }
        out.push(' ');
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out.replace("&amp;", "&")
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
}

fn structured(event: &GoogleCalendarEvent) -> Option<Found> {
    let conference = event.conference.as_ref()?;
    let video = conference
        .entry_points
        .iter()
        .filter(|p| p.entry_point_type == "video")
        .collect::<Vec<_>>();
    if conference.solution_type.as_deref() == Some("hangoutsMeet") {
        for p in &video {
            if let Some(code) = p.meeting_code.as_deref().map(str::to_lowercase)
                && is_meet_code(&code)
            {
                return Some(Found {
                    platform: Platform::Meet,
                    key: format!("meet:{code}"),
                    url: p.uri.clone(),
                });
            }
            if let Some(found) = classify(&p.uri) {
                return Some(found);
            }
        }
        return None;
    }
    // An add-on: only a video entry point on zoom.us counts (rule 2).
    video
        .iter()
        .filter_map(|p| classify(&p.uri))
        .find(|f| f.platform == Platform::Zoom)
}

/// The conference of `event`, or `None` when it has none: such an event is not a calendar
/// meeting (a note can still attach to it by event id).
#[must_use]
pub fn detect(event: &GoogleCalendarEvent) -> Option<Conference> {
    let mut candidates: Vec<Found> = Vec::new();
    if let Some(s) = structured(event) {
        candidates.push(s);
    }
    if let Some(h) = event.hangout_link.as_deref().and_then(classify) {
        candidates.push(h);
    }
    if let Some(location) = event.location.as_deref() {
        candidates.extend(links_in(&strip_html(location)));
    }
    if let Some(description) = event.description.as_deref() {
        candidates.extend(links_in(&strip_html(description)));
    }
    let first = candidates.first()?;
    let (platform, key, url) = (first.platform, first.key.clone(), first.url.clone());
    let multiple_links = candidates.iter().any(|c| c.key != key);
    // Structured data wins (it is first), else the first link of the location, then the description.
    Some(Conference {
        platform,
        key,
        url: JoinUrl(url),
        multiple_links,
    })
}
