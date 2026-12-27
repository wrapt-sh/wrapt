//! G3.16: test email content and safe HTML composition.
use wrapt_mail::templates::TestEmail;
use wrapt_mail_api::EmailTemplate;

#[test]
fn test_email_escapes_requester_and_links_to_a_safe_origin() {
    let template = TestEmail {
        requested_by: "<Maya & co>".to_owned(),
        app_origin: "http://localhost:5173".to_owned(),
    };
    assert_eq!(TestEmail::ID, "mail.test");
    assert_eq!(template.subject(), "Wrapt test email");
    assert!(template.text().contains("<Maya & co>"));
    assert!(template.text().contains("http://localhost:5173"));
    let html = template.html();
    assert!(html.as_str().contains("&lt;Maya &amp; co&gt;"));
    assert!(
        html.as_str()
            .contains("<a href=\"http://localhost:5173\">Open Wrapt</a>")
    );
    assert!(html.as_str().starts_with("<!DOCTYPE html>"));
}

#[test]
fn test_email_shows_a_refused_origin_as_escaped_text_without_a_link() {
    let template = TestEmail {
        requested_by: "Maya".to_owned(),
        app_origin: "https://app.wrapt.example/\"bad".to_owned(),
    };
    let html = template.html();
    assert!(!html.as_str().contains("<a "));
    assert!(
        html.as_str()
            .contains("https://app.wrapt.example/&quot;bad")
    );
}
