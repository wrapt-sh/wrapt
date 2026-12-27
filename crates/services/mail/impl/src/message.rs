//! MIME construction. Any parser/builder failure becomes a content-free permanent error.

use lettre::Message;
use lettre::message::{
    MultiPart, SinglePart,
    header::{ContentType, Header, HeaderName, HeaderValue},
};
use wrapt_mail_api::{Mailbox, codes};

use crate::{OutgoingEmail, TransportError};

pub(crate) fn build(email: &OutgoingEmail, from: &Mailbox) -> Result<Message, TransportError> {
    let invalid = || TransportError::Permanent {
        code: codes::INVALID_MESSAGE,
        smtp_status: None,
    };
    let from_address: lettre::Address = from.address().parse().map_err(|_| invalid())?;
    let message_id = format!("<{}@{}>", email.id, from_address.domain());
    let to_address = email.to.address().parse().map_err(|_| invalid())?;
    let builder = Message::builder()
        .from(lettre::message::Mailbox::new(
            from.name().map(str::to_owned),
            from_address,
        ))
        .to(lettre::message::Mailbox::new(
            email.to.name().map(str::to_owned),
            to_address,
        ))
        .subject(&email.subject)
        .message_id(Some(message_id))
        .header(AutoSubmitted);
    let plain = SinglePart::builder()
        .header(ContentType::TEXT_PLAIN)
        .body(email.text.clone());
    match &email.html {
        Some(html) => builder.multipart(
            MultiPart::alternative().singlepart(plain).singlepart(
                SinglePart::builder()
                    .header(ContentType::TEXT_HTML)
                    .body(html.clone()),
            ),
        ),
        None => builder.singlepart(plain),
    }
    .map_err(|_| invalid())
}

#[derive(Clone)]
struct AutoSubmitted;

impl Header for AutoSubmitted {
    fn name() -> HeaderName {
        HeaderName::new_from_ascii_str("Auto-Submitted")
    }
    fn parse(value: &str) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        if value == "auto-generated" {
            Ok(Self)
        } else {
            Err("invalid Auto-Submitted header".into())
        }
    }
    fn display(&self) -> HeaderValue {
        HeaderValue::new(Self::name(), "auto-generated".to_owned())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use wrapt_mail_api::{EmailId, Html, Mailbox, codes};

    fn outgoing(html: bool) -> crate::OutgoingEmail {
        crate::OutgoingEmail {
            id: EmailId::new(),
            from: Mailbox::new("wrapt@wrapt.example", Some("Wrapt")).unwrap(),
            to: Mailbox::new("maya@wrapt.example", Some("Maya Example")).unwrap(),
            subject: "Grüße — test".to_owned(),
            text: "Hello, Maya.".to_owned(),
            html: html.then(|| Html::trusted("<p>Hello, Maya.</p>").as_str().to_owned()),
        }
    }

    fn build(email: &OutgoingEmail) -> Result<Message, TransportError> {
        super::build(email, &email.from)
    }

    #[test]
    fn message_headers_preserve_mailboxes_encode_unicode_and_set_automatic_identity() {
        let outgoing = outgoing(true);
        let message = build(&outgoing).unwrap();
        let raw = String::from_utf8(message.formatted()).unwrap();
        assert!(
            raw.contains("From: Wrapt <wrapt@wrapt.example>\r\n"),
            "{raw}"
        );
        assert!(
            raw.contains("To: \"Maya Example\" <maya@wrapt.example>\r\n"),
            "{raw}"
        );
        assert!(raw.contains("Subject: =?utf-8?"), "{raw}");
        assert!(!raw.contains("Subject: Grüße"));
        assert_eq!(
            message
                .headers()
                .get::<lettre::message::header::Subject>()
                .unwrap()
                .as_ref(),
            outgoing.subject
        );
        assert!(
            raw.contains(&format!("Message-ID: <{}@wrapt.example>\r\n", outgoing.id)),
            "{raw}"
        );
        assert!(raw.contains("Auto-Submitted: auto-generated\r\n"));
        assert!(raw.contains("Date: "));
    }

    #[test]
    fn html_uses_alternative_parts_in_plain_then_html_order() {
        let raw = String::from_utf8(build(&outgoing(true)).unwrap().formatted()).unwrap();
        assert!(raw.contains("Content-Type: multipart/alternative;"));
        let plain = raw.find("Content-Type: text/plain; charset=utf-8").unwrap();
        let html = raw.find("Content-Type: text/html; charset=utf-8").unwrap();
        assert!(plain < html);
        assert!(raw.contains("Hello, Maya."));
        assert!(raw.contains("<p>Hello, Maya.</p>"));
    }

    #[test]
    fn no_html_builds_a_single_plain_part() {
        let raw = String::from_utf8(build(&outgoing(false)).unwrap().formatted()).unwrap();
        assert!(raw.contains("Content-Type: text/plain; charset=utf-8"));
        assert!(!raw.contains("multipart/"));
        assert!(!raw.contains("text/html"));
    }

    #[test]
    fn an_address_lettre_cannot_build_is_a_content_free_permanent_error() {
        let mut outgoing = outgoing(false);
        outgoing.to = Mailbox::new("maya@invalid..example", None).unwrap();
        let e = build(&outgoing).unwrap_err();
        assert!(!e.is_transient());
        assert_eq!(e.code(), codes::INVALID_MESSAGE);
        assert!(!format!("{e:?} {e}").contains('@'));
    }
}
