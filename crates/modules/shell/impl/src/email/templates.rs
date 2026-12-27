//! The notification email templates and their frozen inputs (plan D8, D9).
//!
//! Content is stored as inputs (serde JSON), never as rendered HTML; rendering is deterministic, so
//! a retry carries the same fingerprint. Titles and links only: never an item body (ADR-0019).

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_mail_api::{EmailTemplate, Html, html, single_line};
use wrapt_shell_api::InboxClass;

/// The budget for the serialised digest content: well under the delivery table's 256 KiB CHECK.
pub const DIGEST_CONTENT_BUDGET: usize = 200 * 1024;

const TITLE_CHARS: usize = 300;
const SUBJECT_CHARS: usize = 150;

/// One row of an email: an Inbox item with its title already frozen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemLine {
    /// The Inbox item.
    pub item_id: Uuid,
    /// The item's subject, if any.
    pub subject_id: Option<Uuid>,
    /// The item's type id.
    pub type_id: String,
    /// The title as it appears: the fallback or the redaction is already applied.
    pub title: String,
    /// The canonical reference text for `/r/<ref>`; `None` links the Inbox.
    pub reference: Option<String>,
    /// Whether the title was replaced because the subject has a data class (D9).
    pub redacted: bool,
}

/// The frozen inputs of one immediate email.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImmediateContent {
    /// The recipient's address.
    pub to_address: String,
    /// The recipient's display name.
    pub to_name: Option<String>,
    /// The application origin.
    pub origin: String,
    /// The item.
    pub item: ItemLine,
}

/// The frozen inputs of one digest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigestContent {
    /// The recipient's address.
    pub to_address: String,
    /// The recipient's display name.
    pub to_name: Option<String>,
    /// The application origin.
    pub origin: String,
    /// The listed needs-action rows.
    pub needs_action: Vec<ItemLine>,
    /// How many more needs-action rows there are.
    pub needs_action_more: u32,
    /// Whether counting stopped at the cap, so the real number is "or more".
    #[serde(default)]
    pub needs_action_capped: bool,
    /// The listed mention rows.
    pub mentions: Vec<ItemLine>,
    /// How many more mention rows there are.
    pub mentions_more: u32,
    /// Whether counting stopped at the cap, so the real number is "or more".
    #[serde(default)]
    pub mentions_capped: bool,
}

/// The module's display name for "An item in {module}".
#[must_use]
pub fn module_label(module: &str) -> String {
    match module {
        "revenue" => "Revenue".to_owned(),
        "crm" => "CRM".to_owned(),
        "analytics" => "Analytics".to_owned(),
        "meetings" => "Meetings".to_owned(),
        other => {
            let mut chars = other.chars();
            chars.next().map_or_else(
                || "Wrapt".to_owned(),
                |first| first.to_uppercase().chain(chars).collect(),
            )
        }
    }
}

fn class_fallback(class: InboxClass) -> &'static str {
    match class {
        InboxClass::Mention => "New mention",
        InboxClass::Assignment => "New assignment",
        InboxClass::ReviewRequest => "Review requested",
        InboxClass::ActionItem => "New action item",
        InboxClass::DecisionDue => "Decision due",
        InboxClass::Alert => "New alert",
    }
}

/// The title to freeze and whether it was redacted. With `Some(module)` (a data-class subject)
/// the title appears nowhere; otherwise it is one line of at most 300 characters, or the class's
/// fixed fallback when nothing is left.
#[must_use]
pub fn freeze_title(
    title: &str,
    class: InboxClass,
    redacted_module: Option<&str>,
) -> (String, bool) {
    if let Some(module) = redacted_module {
        return (format!("An item in {}", module_label(module)), true);
    }
    let line = single_line(title, TITLE_CHARS);
    if line.is_empty() {
        (class_fallback(class).to_owned(), false)
    } else {
        (line, false)
    }
}

/// Reduces a digest to the budget: while the serialisation is too big, the last row of the larger
/// section (needs action on a tie) moves into that section's "more" count. Deterministic.
pub fn fit_digest(content: &mut DigestContent, max_bytes: usize) {
    let size = |v: &Vec<ItemLine>| serde_json::to_vec(v).map_or(usize::MAX, |b| b.len());
    while serde_json::to_vec(content).map_or(usize::MAX, |b| b.len()) > max_bytes {
        let from_needs = size(&content.needs_action) >= size(&content.mentions);
        let (rows, more) = if from_needs {
            (&mut content.needs_action, &mut content.needs_action_more)
        } else {
            (&mut content.mentions, &mut content.mentions_more)
        };
        if rows.pop().is_none() {
            // The other section may still hold rows.
            let (rows, more) = if from_needs {
                (&mut content.mentions, &mut content.mentions_more)
            } else {
                (&mut content.needs_action, &mut content.needs_action_more)
            };
            if rows.pop().is_none() {
                return;
            }
            *more = more.saturating_add(1);
        } else {
            *more = more.saturating_add(1);
        }
    }
}

/// "+5 more", or "+980 or more" when counting stopped at the cap.
fn more_label(more: u32, capped: bool) -> String {
    if capped {
        format!("+{more} or more")
    } else {
        format!("+{more} more")
    }
}

fn origin_of(origin: &str) -> &str {
    origin.trim_end_matches('/')
}

fn item_url(origin: &str, item: &ItemLine) -> String {
    match &item.reference {
        Some(r) => format!("{}/r/{r}", origin_of(origin)),
        None => format!("{}/inbox", origin_of(origin)),
    }
}

fn encode(value: &str) -> String {
    form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn link_or_text(href: &str, label: &str) -> Html {
    Html::link(href, label).unwrap_or_else(|_| Html::escape(label))
}

fn greeting(name: Option<&str>) -> String {
    match name.map(|n| single_line(n, 100)).filter(|n| !n.is_empty()) {
        Some(n) => format!("Hello {n},"),
        None => "Hello,".to_owned(),
    }
}

fn html_greeting(name: Option<&str>) -> Html {
    match name.map(|n| single_line(n, 100)).filter(|n| !n.is_empty()) {
        Some(n) => html!["<p>Hello ", n, ",</p>"],
        None => html!["<p>Hello,</p>"],
    }
}

/// The email for one Inbox item (`shell.notification`).
pub struct ImmediateEmail<'a> {
    content: &'a ImmediateContent,
}

impl<'a> ImmediateEmail<'a> {
    /// A template over frozen content.
    #[must_use]
    pub fn new(content: &'a ImmediateContent) -> Self {
        Self { content }
    }

    fn unsubscribe_url(&self) -> String {
        format!(
            "{}/settings/notifications?type={}&channel=email_immediate",
            origin_of(&self.content.origin),
            encode(&self.content.item.type_id)
        )
    }
}

impl EmailTemplate for ImmediateEmail<'_> {
    const ID: &'static str = "shell.notification";

    fn subject(&self) -> String {
        single_line(&self.content.item.title, SUBJECT_CHARS)
    }

    fn text(&self) -> String {
        let c = self.content;
        format!(
            "{}\n\n{}\n\nOpen in Wrapt: {}\n\nStop emails like this: {}\n",
            greeting(c.to_name.as_deref()),
            c.item.title,
            item_url(&c.origin, &c.item),
            self.unsubscribe_url(),
        )
    }

    fn html(&self) -> Html {
        let c = self.content;
        let open = link_or_text(&item_url(&c.origin, &c.item), "Open in Wrapt");
        let stop = link_or_text(&self.unsubscribe_url(), "Turn these off");
        Html::document(
            &self.subject(),
            html![
                html_greeting(c.to_name.as_deref()),
                "<p><strong>",
                &c.item.title,
                "</strong></p><p>",
                open,
                "</p><p style=\"color: #6b7280; font-size: 13px;\">Stop emails like this: ",
                stop,
                "</p>"
            ],
        )
    }
}

/// The digest email (`shell.digest`).
pub struct DigestEmail<'a> {
    content: &'a DigestContent,
}

impl<'a> DigestEmail<'a> {
    /// A template over frozen content.
    #[must_use]
    pub fn new(content: &'a DigestContent) -> Self {
        Self { content }
    }

    fn settings_url(&self) -> String {
        format!(
            "{}/settings/notifications?channel=email_digest",
            origin_of(&self.content.origin)
        )
    }

    fn inbox_url(&self) -> String {
        format!("{}/inbox", origin_of(&self.content.origin))
    }

    fn text_section(
        &self,
        out: &mut String,
        heading: &str,
        rows: &[ItemLine],
        more: u32,
        capped: bool,
    ) {
        if rows.is_empty() && more == 0 {
            return;
        }
        out.push_str(heading);
        out.push('\n');
        for row in rows {
            out.push_str(&format!(
                "- {} ({})\n",
                row.title,
                item_url(&self.content.origin, row)
            ));
        }
        if more > 0 {
            out.push_str(&format!(
                "- {} in your Inbox ({})\n",
                more_label(more, capped),
                self.inbox_url()
            ));
        }
        out.push('\n');
    }

    fn html_section(
        &self,
        out: &mut Html,
        heading: &'static str,
        rows: &[ItemLine],
        more: u32,
        capped: bool,
    ) {
        if rows.is_empty() && more == 0 {
            return;
        }
        out.push(html![
            "<h2 style=\"font-size: 16px;\">",
            heading,
            "</h2><ul>"
        ]);
        for row in rows {
            out.push(html![
                "<li>",
                link_or_text(&item_url(&self.content.origin, row), &row.title),
                "</li>"
            ]);
        }
        if more > 0 {
            out.push(html![
                "<li>",
                link_or_text(
                    &self.inbox_url(),
                    &format!("{} in your Inbox", more_label(more, capped))
                ),
                "</li>"
            ]);
        }
        out.push_trusted("</ul>");
    }
}

impl EmailTemplate for DigestEmail<'_> {
    const ID: &'static str = "shell.digest";

    fn subject(&self) -> String {
        let c = self.content;
        let n = c.needs_action.len() + c.needs_action_more as usize;
        let m = c.mentions.len() + c.mentions_more as usize;
        let n = if c.needs_action_capped {
            format!("{n}+")
        } else {
            n.to_string()
        };
        let m = if c.mentions_capped {
            format!("{m}+")
        } else {
            m.to_string()
        };
        format!("Wrapt digest: {n} need action, {m} mentions")
    }

    fn text(&self) -> String {
        let c = self.content;
        let mut out = format!("{}\n\n", greeting(c.to_name.as_deref()));
        self.text_section(
            &mut out,
            "Needs action",
            &c.needs_action,
            c.needs_action_more,
            c.needs_action_capped,
        );
        self.text_section(
            &mut out,
            "Mentions",
            &c.mentions,
            c.mentions_more,
            c.mentions_capped,
        );
        out.push_str(&format!(
            "Change or stop this digest: {}\n",
            self.settings_url()
        ));
        out
    }

    fn html(&self) -> Html {
        let c = self.content;
        let mut body = html_greeting(c.to_name.as_deref());
        self.html_section(
            &mut body,
            "Needs action",
            &c.needs_action,
            c.needs_action_more,
            c.needs_action_capped,
        );
        self.html_section(
            &mut body,
            "Mentions",
            &c.mentions,
            c.mentions_more,
            c.mentions_capped,
        );
        body.push(html![
            "<p style=\"color: #6b7280; font-size: 13px;\">Change or stop this digest: ",
            link_or_text(&self.settings_url(), "Notification settings"),
            "</p>"
        ]);
        Html::document(&self.subject(), body)
    }
}
