//! Platform mail registration and the operator's `send-test-email` command (ADR-0015 D11).

use std::sync::Arc;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_identity::password::{PasswordResetNotifier, ResetNotice};
use wrapt_identity::{MagicLinkNotice, MagicLinkNotifier, SignupNotice, SignupNotifier};
use wrapt_mail::Mail;
use wrapt_mail::templates::TestEmail;
use wrapt_mail_api::{
    EmailError, EmailId, EmailMessage, EmailSender, EmailTemplate, Html, Mailbox, html, single_line,
};

use crate::{App, AppBuilder};

/// Registers mail's storage, queue and handlers as a platform service.
pub(crate) fn register(app: &mut AppBuilder) {
    app.migrations(wrapt_mail::migrator_spec())
        .queue(wrapt_mail::queue_spec())
        .job_kind_with(|p| wrapt_mail::send_job(p.mail.core()))
        .job_kind_with(|p| wrapt_mail::purge_job(p.mail.core()))
        .schedule(wrapt_mail::purge_schedule());
    app.privacy_with(|p| {
        wrapt_mail::privacy_entry(Arc::new(wrapt_mail::MailPrivacy::new(
            p.db.clone(),
            p.clock.clone(),
        )))
    });
}

/// The password-reset email: the link only, no tracking. It is sent when the person asked for it;
/// an admin-issued link is handed over by the admin and never mailed.
struct PasswordResetEmail<'a> {
    link: &'a str,
    expires_at: wrapt_core::time::Timestamp,
}

impl EmailTemplate for PasswordResetEmail<'_> {
    const ID: &'static str = "identity.password_reset";

    fn subject(&self) -> String {
        single_line("Choose a new Wrapt password", 120)
    }

    fn text(&self) -> String {
        format!(
            "Someone asked to reset the password of your Wrapt account. Open this link to \
             choose a new one: {}\n\nThe link works until {} and can be used once. If it was not \
             you, ignore this email: your password stays as it is.",
            self.link, self.expires_at,
        )
    }

    fn html(&self) -> Html {
        let link = Html::link(self.link, "Choose a new password")
            .unwrap_or_else(|_| Html::escape(self.link));
        Html::document(
            "Choose a new password",
            html![
                "<p>Someone asked to reset the password of your Wrapt account. ",
                link,
                "</p><p>The link works until ",
                self.expires_at.to_string(),
                " and can be used once. If it was not you, ignore this email: your password stays \
                 as it is.</p>"
            ],
        )
    }
}

/// Delivers password-reset links through the platform mail service, exactly like the invite email.
/// Identity cannot depend on the mail crate, so it is given this notifier (present only when mail is
/// enabled). Always installed; it is available only while mail is on. Nothing here logs the
/// address or the link.
pub(crate) struct ResetMailer {
    // Held weakly: identity outlives the composition in a reference cycle, and a strong `Mail`
    // here would keep the transport alive after the app is dropped.
    sender: Arc<dyn EmailSender>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    clock: Arc<dyn Clock>,
}

impl ResetMailer {
    pub(crate) fn new(mail: &Mail, clock: Arc<dyn Clock>) -> Self {
        Self {
            sender: mail.weak_sender(),
            enabled: mail.weak_availability(),
            clock,
        }
    }
}

impl PasswordResetNotifier for ResetMailer {
    fn available(&self) -> bool {
        (self.enabled)()
    }

    fn notify<'a>(&'a self, notice: &'a ResetNotice) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let message = Mailbox::new(&notice.to, None).and_then(|to| {
                EmailMessage::from_template(
                    to,
                    &PasswordResetEmail {
                        link: &notice.link,
                        expires_at: notice.expires_at,
                    },
                    format!("identity.password_reset:{}", notice.reset_id),
                )
            });
            let Ok(message) = message else {
                tracing::warn!(reset_id = %notice.reset_id, "password reset email not built");
                return;
            };
            let cx = Ctx::system("identity.password_reset", self.clock.clone());
            if let Err(error) = self.sender.send(&cx, message).await {
                // The error names a closed code, never an address or the link.
                tracing::warn!(%error, reset_id = %notice.reset_id, "password reset email not sent");
            }
        })
    }
}

/// The magic-link email: the link only, no tracking. It is sent when the person asked for it.
struct MagicLinkEmail<'a> {
    link: &'a str,
    expires_at: wrapt_core::time::Timestamp,
}

impl EmailTemplate for MagicLinkEmail<'_> {
    const ID: &'static str = "identity.magic_link";

    fn subject(&self) -> String {
        single_line("Your Wrapt sign-in link", 120)
    }

    fn text(&self) -> String {
        format!(
            "Someone asked to sign in to Wrapt with this address. Open this link to sign in: \
             {}\n\nOpen it in the browser where you asked for it. The link works until {} and \
             can be used once. If it was not you, ignore this email: nothing happens.",
            self.link, self.expires_at,
        )
    }

    fn html(&self) -> Html {
        let link =
            Html::link(self.link, "Sign in to Wrapt").unwrap_or_else(|_| Html::escape(self.link));
        Html::document(
            "Your sign-in link",
            html![
                "<p>Someone asked to sign in to Wrapt with this address. ",
                link,
                "</p><p>Open it in the browser where you asked for it. The link works until ",
                self.expires_at.to_string(),
                " and can be used once. If it was not you, ignore this email: nothing happens.</p>"
            ],
        )
    }
}

/// Delivers magic links through the platform mail service, like [`ResetMailer`]. Always installed
/// and available only while mail is on (OS6j D5); nothing here logs the address or the link.
pub(crate) struct MagicLinkMailer {
    sender: Arc<dyn EmailSender>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    clock: Arc<dyn Clock>,
}

impl MagicLinkMailer {
    pub(crate) fn new(mail: &Mail, clock: Arc<dyn Clock>) -> Self {
        Self {
            sender: mail.weak_sender(),
            enabled: mail.weak_availability(),
            clock,
        }
    }
}

impl MagicLinkNotifier for MagicLinkMailer {
    fn available(&self) -> bool {
        (self.enabled)()
    }

    fn notify<'a>(&'a self, notice: &'a MagicLinkNotice) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let message = Mailbox::new(&notice.to, None).and_then(|to| {
                EmailMessage::from_template(
                    to,
                    &MagicLinkEmail {
                        link: &notice.link,
                        expires_at: notice.expires_at,
                    },
                    format!("identity.magic_link:{}", notice.link_id),
                )
            });
            let Ok(message) = message else {
                tracing::warn!(link_id = %notice.link_id, "magic link email not built");
                return;
            };
            let cx = Ctx::system("identity.magic_link", self.clock.clone());
            if let Err(error) = self.sender.send(&cx, message).await {
                tracing::warn!(%error, link_id = %notice.link_id, "magic link email not sent");
            }
        })
    }
}

/// The sign-up confirmation email: the link only, no tracking. It is sent to the address that
/// asked to join, so the person proves they read it.
struct SignupConfirmEmail<'a> {
    link: &'a str,
    expires_at: wrapt_core::time::Timestamp,
}

impl EmailTemplate for SignupConfirmEmail<'_> {
    const ID: &'static str = "identity.signup_confirm";

    fn subject(&self) -> String {
        single_line("Confirm your Wrapt sign-up", 120)
    }

    fn text(&self) -> String {
        format!(
            "Someone asked to join Wrapt with this address. Open this link to confirm it: \
             {}\n\nThe link works until {} and can be used once. If it was not you, ignore this \
             email: nothing is created.",
            self.link, self.expires_at,
        )
    }

    fn html(&self) -> Html {
        let link = Html::link(self.link, "Confirm your address")
            .unwrap_or_else(|_| Html::escape(self.link));
        Html::document(
            "Confirm your address",
            html![
                "<p>Someone asked to join Wrapt with this address. ",
                link,
                "</p><p>The link works until ",
                self.expires_at.to_string(),
                " and can be used once. If it was not you, ignore this email: nothing is \
                 created.</p>"
            ],
        )
    }
}

/// Delivers sign-up confirmation links through the platform mail service. Always installed; it is
/// available only while mail is enabled, so "a notifier is available" means "mail is configured"
/// to identity. Nothing here logs the address or the link.
pub(crate) struct SignupMailer {
    sender: Arc<dyn EmailSender>,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    clock: Arc<dyn Clock>,
}

impl SignupMailer {
    pub(crate) fn new(mail: &Mail, clock: Arc<dyn Clock>) -> Self {
        Self {
            sender: mail.weak_sender(),
            enabled: mail.weak_availability(),
            clock,
        }
    }
}

impl SignupNotifier for SignupMailer {
    fn available(&self) -> bool {
        (self.enabled)()
    }

    fn notify<'a>(&'a self, notice: &'a SignupNotice) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let message = Mailbox::new(&notice.to, None).and_then(|to| {
                EmailMessage::from_template(
                    to,
                    &SignupConfirmEmail {
                        link: &notice.link,
                        expires_at: notice.expires_at,
                    },
                    format!("identity.signup_confirm:{}", notice.delivery_key),
                )
            });
            let Ok(message) = message else {
                tracing::warn!(request_id = %notice.request_id, "sign-up email not built");
                return;
            };
            let cx = Ctx::system("identity.signup_confirm", self.clock.clone());
            if let Err(error) = self.sender.send(&cx, message).await {
                // The error names a closed code, never an address or the link.
                tracing::warn!(%error, request_id = %notice.request_id, "sign-up email not sent");
            }
        })
    }
}

/// Why the operator's test email could not be queued. No variant contains a recipient value.
#[derive(Debug, thiserror::Error)]
pub enum SendTestEmailError {
    /// Mail must be enabled before an operator can test delivery.
    #[error(
        "mail is disabled: set [mail] transport = \"smtp\" (config/development.toml sends to Mailpit at http://localhost:8025)"
    )]
    Disabled,
    /// A field failed validation or the mail service could not enqueue the message.
    #[error(transparent)]
    Email(#[from] EmailError),
}

/// Enqueues the platform's test template as the system actor; a running worker delivers it.
///
/// # Errors
/// [`SendTestEmailError`] when mail is disabled, a field is invalid or enqueueing fails.
pub async fn send_test_email(app: &App, to: &str) -> Result<EmailId, SendTestEmailError> {
    if !app.platform.mail.is_enabled() {
        return Err(SendTestEmailError::Disabled);
    }
    let to = Mailbox::new(to, None)?;
    let message = EmailMessage::from_template(
        to,
        &TestEmail {
            requested_by: "wrapt-server send-test-email".into(),
            app_origin: app.platform.http.app_origin.clone(),
        },
        format!("mail.test:{}", Uuid::now_v7()),
    )?;
    let cx = Ctx::system("mail.test", app.platform.clock.clone());
    let receipt = app.platform.mail.sender().enqueue(&cx, message).await?;
    Ok(receipt.id)
}
