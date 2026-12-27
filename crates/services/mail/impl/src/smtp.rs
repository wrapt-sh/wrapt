//! One fresh lettre connection per attempt; dropping an attempt cannot pollute the next one.

use std::{error::Error as _, time::Duration};

use futures_core::future::BoxFuture;
use lettre::{
    Message,
    transport::smtp::{
        authentication::{Credentials, Mechanism},
        client::{AsyncSmtpConnection, Tls, TlsParameters},
        commands::{Data, Mail, Rcpt},
        extension::{ClientId, Extension, MailBodyParameter, MailParameter},
        response::Response,
    },
};
use wrapt_mail_api::{Mailbox, codes};

use crate::{
    OutgoingEmail, SmtpConfig, SmtpStatus, TlsMode, Transport, TransportError, TransportReceipt,
    message, reply,
};

const QUIT_GRACE: Duration = Duration::from_secs(2);

/// SMTP delivery with rustls and an attempt budget through the message reply. No connection pool.
pub struct SmtpTransport {
    host: String,
    port: u16,
    tls: Tls,
    hello_name: ClientId,
    credentials: Option<Credentials>,
    from: Mailbox,
    budget: Duration,
}

impl SmtpTransport {
    /// Build an SMTP transport from validated settings and the configured sender.
    ///
    /// The caller runs `MailConfig::check` first to enforce the environment's TLS rules.
    ///
    /// # Errors
    /// A redacted transport error if lettre cannot construct the TLS configuration.
    pub fn new(config: &SmtpConfig, from: Mailbox) -> Result<Self, TransportError> {
        let tls = match config.tls {
            TlsMode::None => Tls::None,
            TlsMode::Starttls => {
                Tls::Required(TlsParameters::new(config.host.clone()).map_err(classify)?)
            }
            TlsMode::Tls => {
                Tls::Wrapper(TlsParameters::new(config.host.clone()).map_err(classify)?)
            }
        };
        let budget = Duration::from_secs(config.timeout_secs);
        let credentials = match (&config.username, &config.password) {
            (Some(username), Some(password)) => Some(Credentials::new(
                username.clone(),
                password.expose().to_owned(),
            )),
            _ => None,
        };
        Ok(Self {
            host: config.host.clone(),
            port: config.port,
            tls,
            hello_name: ClientId::default(),
            credentials,
            from,
            budget,
        })
    }

    async fn connect(&self) -> Result<AsyncSmtpConnection, TransportError> {
        let wrapper_tls = match &self.tls {
            Tls::Wrapper(parameters) => Some(parameters.clone()),
            _ => None,
        };
        let mut conn = AsyncSmtpConnection::connect_tokio1(
            (self.host.as_str(), self.port),
            Some(self.budget),
            &self.hello_name,
            wrapper_tls,
            None,
        )
        .await
        .map_err(classify)?;
        if let Tls::Required(parameters) = &self.tls {
            if !conn.server_info().supports_feature(Extension::StartTls) {
                return Err(TransportError::Transient {
                    code: codes::TLS,
                    smtp_status: None,
                });
            }
            conn.starttls(parameters.clone(), &self.hello_name)
                .await
                .map_err(classify)?;
        }
        if let Some(credentials) = &self.credentials {
            conn.auth(&[Mechanism::Plain, Mechanism::Login], credentials)
                .await
                .map_err(classify)?;
        }
        Ok(conn)
    }

    async fn deliver(&self, message: &Message) -> Result<Response, TransportError> {
        let (mut conn, result) = tokio::time::timeout(self.budget, async {
            let mut conn = self.connect().await?;
            let result = send_message(&mut conn, message).await;
            Ok::<_, TransportError>((conn, result))
        })
        .await
        .map_err(|_| TransportError::Transient {
            code: codes::TIMEOUT,
            smtp_status: None,
        })??;

        // The message reply decides delivery. QUIT must never delay or mask it.
        // Cancelled exchanges instead drop their connection inside the attempt future.
        tokio::spawn(async move {
            let _ = tokio::time::timeout(QUIT_GRACE, conn.quit()).await;
        });
        result
    }
}

impl Transport for SmtpTransport {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        Box::pin(async move {
            let result = match message::build(email, &self.from) {
                Ok(message) => match self.deliver(&message).await {
                    Ok(response) => {
                        let receipt = TransportReceipt {
                            provider_message_id: response.first_line().and_then(reply::provider_id),
                        };
                        tracing::debug!(message_id = %email.id, code = "sent", smtp_status = %response.code(), "mail transport completed");
                        return Ok(receipt);
                    }
                    Err(error) => error,
                },
                Err(error) => error,
            };
            tracing::warn!(message_id = %email.id, code = result.code(), smtp_status = ?result.smtp_status(), "mail transport failed");
            Err(result)
        })
    }
}

async fn send_message(
    conn: &mut AsyncSmtpConnection,
    message: &Message,
) -> Result<Response, TransportError> {
    let envelope = message.envelope();
    let bytes = message.formatted();
    let mut params = Vec::new();
    let invalid = || TransportError::Permanent {
        code: codes::INVALID_MESSAGE,
        smtp_status: None,
    };
    if envelope
        .from()
        .into_iter()
        .chain(envelope.to())
        .any(|address| {
            let address: &str = address.as_ref();
            !address.is_ascii()
        })
    {
        if !conn.server_info().supports_feature(Extension::SmtpUtfEight) {
            return Err(invalid());
        }
        params.push(MailParameter::SmtpUtfEight);
    }
    if !bytes.is_ascii() {
        if !conn.server_info().supports_feature(Extension::EightBitMime) {
            return Err(invalid());
        }
        params.push(MailParameter::Body(MailBodyParameter::EightBitMime));
    }

    // command/message return negative replies without lettre's abort-and-wait cleanup.
    conn.command(Mail::new(envelope.from().cloned(), params))
        .await
        .map_err(classify)?;
    for to in envelope.to() {
        conn.command(Rcpt::new(to.clone(), vec![]))
            .await
            .map_err(classify)?;
    }
    conn.command(Data).await.map_err(classify)?;
    conn.message(&bytes).await.map_err(classify)
}

fn classify(error: lettre::transport::smtp::Error) -> TransportError {
    let numeric = error.status().map(u16::from);
    let smtp_status = numeric.and_then(|code| {
        // lettre exposes negative reply text only as its source's Display. Extract numbers
        // here, and drop both the source text and lettre error without logging either.
        let enhanced = error
            .source()
            .and_then(|source| reply::enhanced_status(&source.to_string()));
        SmtpStatus::new(code, enhanced)
    });
    let code = if error.is_timeout() {
        codes::TIMEOUT
    } else if error.is_tls() {
        codes::TLS
    } else if matches!(numeric, Some(530 | 534 | 535 | 538)) {
        codes::AUTH
    } else if error.is_transient() {
        codes::SMTP_TRANSIENT
    } else if error.is_permanent() {
        drop(error);
        return TransportError::Permanent {
            code: codes::SMTP_REJECTED,
            smtp_status,
        };
    } else {
        codes::CONNECTION
    };
    drop(error);
    TransportError::Transient { code, smtp_status }
}
