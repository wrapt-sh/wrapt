//! Templates owned by the mail service. Product modules own their notification templates.

use wrapt_mail_api::{EmailTemplate, Html, html};

/// An operator's email to check delivery from a Wrapt instance.
pub struct TestEmail {
    /// The person who requested this test, rendered as escaped text in HTML.
    pub requested_by: String,
    /// Application origin, linked only when accepted by `Html::link`.
    pub app_origin: String,
}

impl EmailTemplate for TestEmail {
    const ID: &'static str = "mail.test";

    fn subject(&self) -> String {
        "Wrapt test email".to_owned()
    }

    fn text(&self) -> String {
        format!(
            "{} requested a test email from Wrapt at {}.\nOpen Wrapt: {}",
            self.requested_by, self.app_origin, self.app_origin
        )
    }

    fn html(&self) -> Html {
        let link = Html::link(&self.app_origin, "Open Wrapt")
            .unwrap_or_else(|_| Html::escape(&self.app_origin));
        Html::document(
            "Wrapt test email",
            html![
                "<p>",
                &self.requested_by,
                " requested a test email from Wrapt at ",
                &self.app_origin,
                ".</p><p>",
                link,
                "</p>"
            ],
        )
    }
}
