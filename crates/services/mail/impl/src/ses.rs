//! Delivery through the Amazon SES v2 API (ADR-0093). The pod's own credentials come from the AWS
//! default chain (EKS Pod Identity); with `role_arn` they assume the platform's shared sender
//! role first, with the configured session tags. No access key and no SMTP password exist.

use std::time::Duration;

use aws_config::BehaviorVersion;
use aws_config::sts::AssumeRoleProvider;
use aws_credential_types::provider::error::CredentialsError;
use aws_sdk_sesv2::Client;
use aws_sdk_sesv2::config::{Region, SharedHttpClient, timeout::TimeoutConfig};
use aws_sdk_sesv2::error::{ProvideErrorMetadata, SdkError};
use aws_sdk_sesv2::primitives::Blob;
use aws_sdk_sesv2::types::{Destination, EmailContent, RawMessage};
use aws_smithy_http_client::tls;
use futures_core::future::BoxFuture;
use tokio::sync::OnceCell;
use wrapt_mail_api::{Mailbox, codes};

use crate::{OutgoingEmail, SesConfig, Transport, TransportError, TransportReceipt, message};

/// SES v2 delivery of the same MIME message the SMTP transport sends (`SendEmail`, raw content).
pub struct SesTransport {
    client: OnceCell<Client>,
    config: SesConfig,
    from: Mailbox,
    budget: Duration,
}

impl SesTransport {
    /// A transport for `config` sending as `from`. Makes no network call: the client and the
    /// role assumption are built on the first send.
    #[must_use]
    pub fn new(config: &SesConfig, from: Mailbox) -> Self {
        Self {
            client: OnceCell::new(),
            config: config.clone(),
            from,
            budget: Duration::from_secs(config.timeout_secs),
        }
    }

    /// A transport over a client built elsewhere, such as one pointed at a fake SES endpoint.
    #[must_use]
    pub fn with_client(client: Client, config: &SesConfig, from: Mailbox) -> Self {
        Self {
            client: OnceCell::new_with(Some(client)),
            ..Self::new(config, from)
        }
    }

    async fn client(&self) -> &Client {
        self.client
            .get_or_init(|| build_client(&self.config, self.budget))
            .await
    }

    async fn deliver(&self, email: &OutgoingEmail) -> Result<TransportReceipt, TransportError> {
        let message = message::build(email, &self.from)?;
        let raw = RawMessage::builder()
            .data(Blob::new(message.formatted()))
            .build()
            .map_err(|_| invalid())?;
        let request = self
            .client()
            .await
            .send_email()
            .from_email_address(self.from.address())
            .destination(
                Destination::builder()
                    .to_addresses(email.to.address())
                    .build(),
            )
            .content(EmailContent::builder().raw(raw).build())
            .set_configuration_set_name(self.config.configuration_set.clone());
        let output = tokio::time::timeout(self.budget, request.send())
            .await
            .map_err(|_| TransportError::Transient {
                code: codes::TIMEOUT,
                smtp_status: None,
            })?
            .map_err(|e| classify(&e))?;
        Ok(TransportReceipt {
            provider_message_id: output.message_id().and_then(provider_id),
        })
    }
}

impl Transport for SesTransport {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        Box::pin(async move {
            match self.deliver(email).await {
                Ok(receipt) => {
                    tracing::debug!(message_id = %email.id, code = "sent", "mail transport completed");
                    Ok(receipt)
                }
                Err(error) => {
                    tracing::warn!(message_id = %email.id, code = error.code(), "mail transport failed");
                    Err(error)
                }
            }
        })
    }
}

fn https_client() -> SharedHttpClient {
    aws_smithy_http_client::Builder::new()
        .tls_provider(tls::Provider::Rustls(
            tls::rustls_provider::CryptoMode::Ring,
        ))
        .build_https()
}

async fn build_client(config: &SesConfig, budget: Duration) -> Client {
    let http = https_client();
    // STS is called in the SES region too: the regional endpoint, reachable from the pod.
    let base = aws_config::defaults(BehaviorVersion::latest())
        .http_client(http)
        .region(Region::new(config.region.clone()))
        .load()
        .await;
    let mut builder = aws_sdk_sesv2::config::Builder::from(&base)
        .timeout_config(TimeoutConfig::builder().operation_timeout(budget).build());
    if let Some(role_arn) = &config.role_arn {
        let mut assume = AssumeRoleProvider::builder(role_arn.clone())
            .session_name(config.session_name.clone())
            .configure(&base);
        if !config.session_tags.is_empty() {
            assume = assume.tags(config.session_tags.clone());
        }
        builder = builder.credentials_provider(assume.build().await);
    }
    Client::from_conf(builder.build())
}

fn invalid() -> TransportError {
    TransportError::Permanent {
        code: codes::INVALID_MESSAGE,
        smtp_status: None,
    }
}

/// Keep SES's message id only when it is a bounded opaque token.
fn provider_id(id: &str) -> Option<String> {
    (matches!(id.len(), 1..=100)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')))
    .then(|| id.to_owned())
}

/// Map an SES or credentials failure onto the closed delivery codes, keeping no provider text.
/// Credential, role and identity problems are `auth` (transient: the operator repairs them);
/// throttling and 5xx are transient; any other refusal of the message is permanent.
fn classify<E: ProvideErrorMetadata, R>(error: &SdkError<E, R>) -> TransportError {
    let transient = |code| TransportError::Transient {
        code,
        smtp_status: None,
    };
    match error {
        SdkError::TimeoutError(_) => transient(codes::TIMEOUT),
        SdkError::DispatchFailure(failure) if failure.is_timeout() => transient(codes::TIMEOUT),
        // Identity resolution (the default chain or the role assumption) fails before sending.
        SdkError::DispatchFailure(failure)
            if failure
                .as_connector_error()
                .is_some_and(|e| credentials_failed(e)) =>
        {
            transient(codes::AUTH)
        }
        SdkError::ServiceError(_) => classify_service(error.code()),
        _ => transient(codes::CONNECTION),
    }
}

fn credentials_failed(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut source = Some(error);
    while let Some(current) = source {
        if current.is::<CredentialsError>() {
            return true;
        }
        source = current.source();
    }
    false
}

fn classify_service(code: Option<&str>) -> TransportError {
    let transient = |code| TransportError::Transient {
        code,
        smtp_status: None,
    };
    match code.unwrap_or_default() {
        "AccessDeniedException"
        | "AccessDenied"
        | "UnrecognizedClientException"
        | "InvalidClientTokenId"
        | "SignatureDoesNotMatch"
        | "ExpiredToken"
        | "ExpiredTokenException"
        | "MailFromDomainNotVerifiedException"
        | "NotFoundException" => transient(codes::AUTH),
        "TooManyRequestsException"
        | "LimitExceededException"
        | "ThrottlingException"
        | "SendingPausedException"
        | "AccountSuspendedException"
        | "InternalFailure"
        | "ServiceUnavailable" => transient(codes::SMTP_TRANSIENT),
        "" => transient(codes::CONNECTION),
        _ => TransportError::Permanent {
            code: codes::SMTP_REJECTED,
            smtp_status: None,
        },
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::collections::BTreeMap;

    use aws_sdk_sesv2::config::{BehaviorVersion, Credentials};
    use rstest::rstest;
    use wiremock::matchers::{header_exists, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};
    use wrapt_mail_api::EmailId;

    use super::*;

    fn config() -> SesConfig {
        SesConfig {
            region: "us-east-2".to_owned(),
            role_arn: None,
            session_name: "wrapt-mail".to_owned(),
            session_tags: BTreeMap::new(),
            configuration_set: Some("harness".to_owned()),
            timeout_secs: 5,
        }
    }

    fn from() -> Mailbox {
        Mailbox::new("wrapt@wrapt.example", Some("Wrapt")).unwrap()
    }

    fn email() -> OutgoingEmail {
        OutgoingEmail {
            id: EmailId::new(),
            from: from(),
            to: Mailbox::new("maya@wrapt.example", Some("Maya Example")).unwrap(),
            subject: "Your digest".to_owned(),
            text: "Hello, Maya.".to_owned(),
            html: None,
        }
    }

    fn transport(server: &MockServer) -> SesTransport {
        let conf = aws_sdk_sesv2::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-2"))
            .endpoint_url(server.uri())
            .http_client(https_client())
            .credentials_provider(Credentials::new(
                "ASIAEXAMPLE",
                "fictional-secret",
                Some("fictional-session".to_owned()),
                None,
                "test",
            ))
            .build();
        SesTransport::with_client(Client::from_conf(conf), &config(), from())
    }

    #[tokio::test]
    async fn sends_the_raw_message_with_the_configuration_set() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v2/email/outbound-emails"))
            .and(header_exists("x-amz-security-token"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"MessageId": "0100-fictional-id"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let outgoing = email();
        let receipt = transport(&server).send(&outgoing).await.unwrap();
        assert_eq!(
            receipt.provider_message_id.as_deref(),
            Some("0100-fictional-id")
        );

        let requests: Vec<Request> = server.received_requests().await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["FromEmailAddress"], "wrapt@wrapt.example");
        assert_eq!(body["Destination"]["ToAddresses"][0], "maya@wrapt.example");
        assert_eq!(body["ConfigurationSetName"], "harness");
        let raw = body["Content"]["Raw"]["Data"].as_str().unwrap();
        let mime = String::from_utf8(
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, raw).unwrap(),
        )
        .unwrap();
        assert!(mime.contains("Auto-Submitted: auto-generated"), "{mime}");
        assert!(
            mime.contains(&format!("Message-ID: <{}@wrapt.example>", outgoing.id)),
            "{mime}"
        );
    }

    #[rstest]
    #[case(400, "MessageRejected", false, codes::SMTP_REJECTED)]
    #[case(400, "BadRequestException", false, codes::SMTP_REJECTED)]
    #[case(403, "AccessDeniedException", true, codes::AUTH)]
    #[case(400, "MailFromDomainNotVerifiedException", true, codes::AUTH)]
    #[case(429, "TooManyRequestsException", true, codes::SMTP_TRANSIENT)]
    #[case(400, "SendingPausedException", true, codes::SMTP_TRANSIENT)]
    #[case(500, "InternalFailure", true, codes::SMTP_TRANSIENT)]
    #[tokio::test]
    async fn service_errors_map_to_closed_codes_without_provider_text(
        #[case] status: u16,
        #[case] error_type: &str,
        #[case] is_transient: bool,
        #[case] code: &str,
    ) {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("x-amzn-ErrorType", error_type)
                    .set_body_json(
                        serde_json::json!({"message": "maya@wrapt.example secret detail"}),
                    ),
            )
            .mount(&server)
            .await;
        let error = transport(&server).send(&email()).await.unwrap_err();
        assert_eq!(error.code(), code);
        assert_eq!(error.is_transient(), is_transient);
        assert!(error.smtp_status().is_none());
        assert!(!format!("{error:?}").contains("maya"));
    }

    #[derive(Debug)]
    struct NoCredentials;

    impl aws_credential_types::provider::ProvideCredentials for NoCredentials {
        fn provide_credentials<'a>(
            &'a self,
        ) -> aws_credential_types::provider::future::ProvideCredentials<'a>
        where
            Self: 'a,
        {
            aws_credential_types::provider::future::ProvideCredentials::ready(Err(
                aws_credential_types::provider::error::CredentialsError::not_loaded(
                    "no Pod Identity association",
                ),
            ))
        }
    }

    #[tokio::test]
    async fn missing_credentials_are_a_transient_auth_failure_without_a_request() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let conf = aws_sdk_sesv2::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-2"))
            .endpoint_url(server.uri())
            .http_client(https_client())
            .credentials_provider(NoCredentials)
            .build();
        let transport = SesTransport::with_client(Client::from_conf(conf), &config(), from());
        let error = transport.send(&email()).await.unwrap_err();
        assert_eq!(error.code(), codes::AUTH);
        assert!(error.is_transient());
    }

    #[tokio::test]
    async fn an_unreachable_endpoint_is_a_transient_connection_failure() {
        let server = MockServer::start().await;
        let transport = transport(&server);
        drop(server);
        let error = transport.send(&email()).await.unwrap_err();
        assert!(error.is_transient());
        assert!(
            [codes::CONNECTION, codes::TIMEOUT].contains(&error.code()),
            "{error:?}"
        );
    }

    #[test]
    fn provider_ids_are_bounded_opaque_tokens() {
        assert_eq!(
            provider_id("0100018b-abc.def_1").as_deref(),
            Some("0100018b-abc.def_1")
        );
        assert_eq!(provider_id(""), None);
        assert_eq!(provider_id("has space"), None);
        assert_eq!(provider_id(&"a".repeat(101)), None);
    }
}
