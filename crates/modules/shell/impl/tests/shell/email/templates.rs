//! The notification email templates through the public API (plan G2 test 4).

use uuid::Uuid;
use wrapt_mail_api::{EmailMessage, EmailTemplate, Mailbox};
use wrapt_shell::{
    DIGEST_CONTENT_BUDGET, DigestContent, DigestEmail, ImmediateContent, ImmediateEmail, ItemLine,
    fit_digest, freeze_title, module_label,
};
use wrapt_shell_api::InboxClass;

const ORIGIN: &str = "https://wrapt.example";

fn line(title: &str, reference: Option<&str>) -> ItemLine {
    ItemLine {
        item_id: Uuid::now_v7(),
        subject_id: reference.map(|_| Uuid::now_v7()),
        type_id: "comments.mention".to_owned(),
        title: title.to_owned(),
        reference: reference.map(str::to_owned),
        redacted: false,
    }
}

fn immediate(title: &str, reference: Option<&str>, origin: &str) -> ImmediateContent {
    ImmediateContent {
        to_address: "user2@wrapt.example".to_owned(),
        to_name: Some("Ada <b>".to_owned()),
        origin: origin.to_owned(),
        item: line(title, reference),
    }
}

fn digest(na: usize, mentions: usize) -> DigestContent {
    DigestContent {
        to_address: "user2@wrapt.example".to_owned(),
        to_name: None,
        origin: format!("{ORIGIN}/"),
        needs_action: (0..na)
            .map(|i| line(&format!("Need {i}"), Some("T-1")))
            .collect(),
        needs_action_more: 0,
        needs_action_capped: false,
        mentions: (0..mentions)
            .map(|i| line(&format!("Mention {i}"), None))
            .collect(),
        mentions_more: 0,
        mentions_capped: false,
    }
}

const UNSUB: &str =
    "https://wrapt.example/settings/notifications?type=comments.mention&channel=email_immediate";

#[test]
fn title_is_escaped_in_html_and_plain_in_text() {
    let c = immediate("<script>&\"'", Some("T-205"), ORIGIN);
    let t = ImmediateEmail::new(&c);
    let html = t.html().into_string();
    assert!(html.contains("&lt;script&gt;&amp;&quot;&#39;"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("Hello Ada &lt;b&gt;,"));
    assert!(t.text().contains("<script>&\"'"));
    assert_eq!(t.subject(), "<script>&\"'");
}

#[test]
fn subject_is_one_line_of_at_most_150_chars() {
    let (title, _) = freeze_title(
        &format!("a\n\tb {}", "x".repeat(400)),
        InboxClass::Mention,
        None,
    );
    let c = immediate(&title, Some("T-1"), ORIGIN);
    let subject = ImmediateEmail::new(&c).subject();
    assert!(subject.chars().count() <= 150);
    assert!(!subject.chars().any(char::is_control));
    assert!(subject.starts_with("a b xxx"));
}

#[test]
fn immediate_links_are_in_both_parts() {
    let c = immediate("Look", Some("T-205"), "https://wrapt.example/");
    let t = ImmediateEmail::new(&c);
    let (text, html) = (t.text(), t.html().into_string());
    assert!(text.contains("Open in Wrapt: https://wrapt.example/r/T-205"));
    assert!(text.contains(&format!("Stop emails like this: {UNSUB}")));
    assert!(html.contains("href=\"https://wrapt.example/r/T-205\""));
    assert!(html.contains(&UNSUB.replace('&', "&amp;")));
    assert!(!html.contains("&channel"));
}

#[test]
fn item_without_a_reference_links_the_inbox() {
    let c = immediate("Look", None, ORIGIN);
    let t = ImmediateEmail::new(&c);
    assert!(t.text().contains("https://wrapt.example/inbox"));
    assert!(
        t.html()
            .into_string()
            .contains("href=\"https://wrapt.example/inbox\"")
    );
}

#[test]
fn data_class_title_is_redacted_everywhere() {
    let (title, redacted) = freeze_title("Q3 churn secrets", InboxClass::Alert, Some("revenue"));
    assert!(redacted);
    assert_eq!(title, "An item in Revenue");
    let mut c = immediate(&title, Some("T-1"), ORIGIN);
    c.item.redacted = true;
    let t = ImmediateEmail::new(&c);
    for part in [t.subject(), t.text(), t.html().into_string()] {
        assert!(part.contains("An item in Revenue"));
        assert!(!part.contains("secrets"));
    }
    assert_eq!(module_label("crm"), "CRM");
    assert_eq!(module_label("analytics"), "Analytics");
    assert_eq!(module_label("meetings"), "Meetings");
    assert_eq!(module_label("tasks"), "Tasks");
}

#[test]
fn refused_origin_renders_as_text() {
    for origin in ["javascript:alert(1)", "ftp://x"] {
        let c = immediate("Look", Some("T-1"), origin);
        let html = ImmediateEmail::new(&c).html().into_string();
        assert!(!html.contains("href"), "{origin}: {html}");
        let mut d = digest(1, 1);
        d.origin = origin.to_owned();
        assert!(!DigestEmail::new(&d).html().into_string().contains("href"));
    }
}

#[test]
fn digest_rows_more_row_and_counts() {
    let mut c = digest(2, 1);
    c.needs_action_more = 5;
    let t = DigestEmail::new(&c);
    assert_eq!(t.subject(), "Wrapt digest: 7 need action, 1 mentions");
    let (text, html) = (t.text(), t.html().into_string());
    assert!(text.contains("+5 more in your Inbox (https://wrapt.example/inbox)"));
    assert!(!text.contains("+0 more"));
    assert!(html.contains("+5 more in your Inbox</a>"));
    assert!(html.contains("href=\"https://wrapt.example/r/T-1\""));
    assert!(html.contains("href=\"https://wrapt.example/inbox\""));
    let footer = "https://wrapt.example/settings/notifications?channel=email_digest";
    assert!(text.contains(&format!("Change or stop this digest: {footer}")));
    assert!(html.contains(footer));
    assert!(text.contains("Needs action") && text.contains("Mentions"));
}

#[test]
fn empty_section_is_omitted() {
    let c = digest(2, 0);
    let t = DigestEmail::new(&c);
    assert!(!t.text().contains("Mentions"));
    assert!(!t.html().into_string().contains("Mentions"));
    assert_eq!(t.subject(), "Wrapt digest: 2 need action, 0 mentions");
}

#[test]
fn rendering_is_deterministic_and_content_round_trips() {
    let c = immediate("Look", Some("T-1"), ORIGIN);
    let (a, b) = (ImmediateEmail::new(&c), ImmediateEmail::new(&c));
    assert_eq!(a.html().as_str(), b.html().as_str());
    assert_eq!(a.text(), b.text());
    let back: ImmediateContent = serde_json::from_value(serde_json::to_value(&c).unwrap()).unwrap();
    assert_eq!(back, c);
    assert_eq!(back.item.type_id, "comments.mention");
    assert!(back.item.subject_id.is_some() && !back.item.redacted);
    let mut d = digest(3, 2);
    d.needs_action_more = 4;
    let back: DigestContent = serde_json::from_slice(&serde_json::to_vec(&d).unwrap()).unwrap();
    assert_eq!(back, d);
    assert_eq!(
        DigestEmail::new(&d).html().as_str(),
        DigestEmail::new(&back).html().as_str()
    );
}

#[test]
fn blank_titles_freeze_to_the_class_fallback_and_validate() {
    for (raw, class, fallback) in [
        ("   \n\t ", InboxClass::Mention, "New mention"),
        ("\u{1b}", InboxClass::Assignment, "New assignment"),
        (
            "\u{1b}\u{1b}",
            InboxClass::ReviewRequest,
            "Review requested",
        ),
        ("", InboxClass::ActionItem, "New action item"),
        (" ", InboxClass::DecisionDue, "Decision due"),
        (" ", InboxClass::Alert, "New alert"),
    ] {
        let (title, redacted) = freeze_title(raw, class, None);
        assert_eq!((title.as_str(), redacted), (fallback, false));
        let c = immediate(&title, Some("T-1"), ORIGIN);
        let to = Mailbox::new(&c.to_address, c.to_name.as_deref()).unwrap();
        let m =
            EmailMessage::from_template(to, &ImmediateEmail::new(&c), "shell.deliver:k").unwrap();
        assert_eq!(m.subject, fallback);
        assert_eq!(m.template, "shell.notification");
    }
    let c = digest(1, 1);
    let to = Mailbox::new(&c.to_address, None).unwrap();
    EmailMessage::from_template(to, &DigestEmail::new(&c), "shell.digest:u:2026-06-01").unwrap();
}

fn worst_case(title: &str) -> DigestContent {
    let reference = format!("T-{}", "9".repeat(40));
    let (title, _) = freeze_title(title, InboxClass::Mention, None);
    let rows = |n| {
        (0..n)
            .map(|_| line(&title, Some(&reference)))
            .collect::<Vec<_>>()
    };
    DigestContent {
        to_address: "user2@wrapt.example".to_owned(),
        to_name: Some("Ada".to_owned()),
        origin: ORIGIN.to_owned(),
        needs_action: rows(20),
        needs_action_more: 980,
        needs_action_capped: false,
        mentions: rows(20),
        mentions_more: 0,
        mentions_capped: false,
    }
}

#[test]
fn worst_case_digests_fit_the_budget() {
    for title in [
        "\u{1F600}".repeat(300),
        "\"".repeat(300),
        "\u{1b}".repeat(300),
    ] {
        let mut c = worst_case(&title);
        fit_digest(&mut c, DIGEST_CONTENT_BUDGET);
        assert!(serde_json::to_vec(&c).unwrap().len() <= DIGEST_CONTENT_BUDGET);
        let to = Mailbox::new(&c.to_address, None).unwrap();
        EmailMessage::from_template(to, &DigestEmail::new(&c), "k").unwrap();
    }
}

#[test]
fn small_budget_moves_rows_into_more_deterministically() {
    let original = worst_case(&"\u{1F600}".repeat(300));
    let (mut a, mut b) = (original.clone(), original.clone());
    fit_digest(&mut a, 4096);
    fit_digest(&mut b, 4096);
    assert_eq!(a, b);
    assert!(serde_json::to_vec(&a).unwrap().len() <= 4096);
    let rows = |c: &DigestContent| u32::try_from(c.needs_action.len() + c.mentions.len()).unwrap();
    assert!(rows(&a) < rows(&original));
    // Nothing is lost: listed rows plus "more" stay constant.
    assert_eq!(
        rows(&a) + a.needs_action_more + a.mentions_more,
        rows(&original) + original.needs_action_more + original.mentions_more
    );
    // A budget no row can meet empties both sections and terminates.
    let mut z = original.clone();
    fit_digest(&mut z, 10);
    assert!(z.needs_action.is_empty() && z.mentions.is_empty());
    // Content that already fits is untouched.
    let mut small = digest(2, 2);
    let before = small.clone();
    fit_digest(&mut small, DIGEST_CONTENT_BUDGET);
    assert_eq!(small, before);
}

#[test]
fn a_capped_section_says_or_more_instead_of_an_exact_number() {
    let mut d = digest(20, 2);
    d.needs_action_more = 980;
    d.needs_action_capped = true;
    let email = DigestEmail::new(&d);
    assert_eq!(
        email.subject(),
        "Wrapt digest: 1000+ need action, 2 mentions"
    );
    assert!(email.text().contains("+980 or more in your Inbox"));
    assert!(email.html().as_str().contains("+980 or more in your Inbox"));
    assert!(!email.text().contains("+980 more"));
    // Not capped: the exact wording.
    d.needs_action_capped = false;
    let email = DigestEmail::new(&d);
    assert_eq!(
        email.subject(),
        "Wrapt digest: 1000 need action, 2 mentions"
    );
    assert!(email.text().contains("+980 more in your Inbox"));
    // Frozen content from before the field existed still decodes.
    let mut json = serde_json::to_value(&d).unwrap();
    json.as_object_mut().unwrap().remove("needs_action_capped");
    json.as_object_mut().unwrap().remove("mentions_capped");
    let back: DigestContent = serde_json::from_value(json).unwrap();
    assert!(!back.needs_action_capped && !back.mentions_capped);
}
