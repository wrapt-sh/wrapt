//! The configured ClickHouse handle (plan D4).

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use clickhouse::{Client, Compression};
use garde::Validate;

use crate::{ClickHouseConfig, Databases};

/// What a ClickHouse call can fail with. The text never contains the password.
#[derive(Debug, Clone, thiserror::Error)]
pub enum ClickHouseError {
    /// The configuration is not usable (empty URL, bad URL, ...).
    #[error("invalid ClickHouse configuration: {0}")]
    Config(String),
    /// The server did not answer: refused, unreachable, reset.
    #[error("cannot reach ClickHouse at {url}: {message}")]
    Unreachable {
        /// The configured URL (it carries no credentials).
        url: String,
        /// The transport error.
        message: String,
    },
    /// The call did not finish in `request_timeout_secs`.
    #[error("ClickHouse at {url} did not answer within {secs} s")]
    Timeout {
        /// The configured URL.
        url: String,
        /// The configured timeout.
        secs: u64,
    },
    /// The server (or the response) rejected the call.
    #[error("ClickHouse request failed: {0}")]
    Request(String),
}

impl ClickHouseError {
    /// True for [`ClickHouseError::Unreachable`] and [`ClickHouseError::Timeout`]: the server
    /// could not be talked to, as opposed to answering with an error.
    #[must_use]
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable { .. } | Self::Timeout { .. })
    }
}

/// A ClickHouse connection handle: cheap to clone (one `Arc`), built without IO.
///
/// The fields live behind an `Arc` so the handle stays pointer-sized inside `Platform` and the
/// futures that hold it (the `clickhouse::Client` alone is several hundred bytes).
#[derive(Clone)]
pub struct ClickHouse {
    inner: Arc<Inner>,
}

#[derive(Clone)]
struct Inner {
    client: Client,
    url: String,
    password: String,
    timeout: Duration,
    databases: Databases,
    /// The query id prefix of a [`ClickHouse::tagged`] handle.
    tag: Option<String>,
}

impl fmt::Debug for ClickHouse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClickHouse")
            .field("url", &self.inner.url)
            .field("timeout", &self.inner.timeout)
            .field("databases", &self.inner.databases)
            .finish_non_exhaustive()
    }
}

impl ClickHouse {
    /// Builds the handle from the configuration. No IO: an unreachable server shows on the first
    /// call.
    ///
    /// # Errors
    /// [`ClickHouseError::Config`] for an invalid or empty (not configured) configuration.
    pub fn connect(config: &ClickHouseConfig) -> Result<Self, ClickHouseError> {
        if !config.is_configured() {
            return Err(ClickHouseError::Config("the URL is empty".to_owned()));
        }
        config
            .validate()
            .map_err(|e| ClickHouseError::Config(e.to_string()))?;
        let client = Client::default()
            .with_url(config.url.trim_end_matches('/'))
            .with_user(&config.user)
            .with_password(config.password.expose())
            .with_compression(Compression::Lz4)
            // ADR-0060: JSON columns travel as `String` fields in RowBinary.
            .with_setting("input_format_binary_read_json_as_string", "1")
            .with_setting("output_format_binary_write_json_as_string", "1");
        Ok(Self {
            inner: Arc::new(Inner {
                client,
                url: config.url.clone(),
                password: config.password.expose().to_owned(),
                timeout: Duration::from_secs(config.request_timeout_secs),
                databases: Databases::default(),
                tag: None,
            }),
        })
    }

    /// A handle whose [`client`](Self::client), [`insert_client`](Self::insert_client) and
    /// [`execute`](Self::execute) set the ClickHouse setting `query_id` to `<prefix><uuid v7>` on
    /// every call, a fresh id each time. Every query of the handle can then be found, and killed,
    /// by its prefix (see [`settle::settled`](crate::settle::settled)). Untagged handles are
    /// unchanged.
    ///
    /// One [`Client`] value returned by a tagged handle carries one query id: do not run two
    /// queries at once on the same value (call `client()` again for each query).
    #[must_use]
    pub fn tagged(&self, prefix: &str) -> ClickHouse {
        let mut inner = (*self.inner).clone();
        inner.tag = Some(prefix.to_owned());
        ClickHouse {
            inner: Arc::new(inner),
        }
    }

    /// The base client, with a fresh query id when the handle is tagged.
    fn base(&self) -> Client {
        match &self.inner.tag {
            Some(prefix) => self
                .inner
                .client
                .clone()
                .with_setting("query_id", format!("{prefix}{}", uuid::Uuid::now_v7())),
            None => self.inner.client.clone(),
        }
    }

    /// The handle with the database names in use (placeholder to actual name).
    #[must_use]
    pub fn with_databases(mut self, databases: Databases) -> Self {
        Arc::make_mut(&mut self.inner).databases = databases;
        self
    }

    /// The database names in use.
    #[must_use]
    pub fn databases(&self) -> &Databases {
        &self.inner.databases
    }

    /// The configured URL (it carries no credentials).
    #[must_use]
    pub fn url(&self) -> &str {
        &self.inner.url
    }

    /// The call timeout. The raw [`ClickHouse::client`] does not apply it; wrap long calls with
    /// `tokio::time::timeout`.
    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.inner.timeout
    }

    /// The `clickhouse` client with the JSON-as-string settings
    /// (`input_format_binary_read_json_as_string = 1`, `output_format_binary_write_json_as_string = 1`)
    /// and LZ4 compression. Use [`ClickHouse::map_error`] to turn its errors into
    /// [`ClickHouseError`].
    #[must_use]
    pub fn client(&self) -> Client {
        self.base()
    }

    /// The client for inserting into tables with `JSON` columns (`analytics.events`, `persons`,
    /// `accounts`): [`ClickHouse::client`] with `.with_validation(false)`.
    ///
    /// `clickhouse` 0.15.3 validates a row against the table schema and sends a
    /// `RowBinaryWithNamesAndTypes` header. For a type-hinted column it re-renders the type
    /// without `max_dynamic_types`, so the server refuses the header (`INCORRECT_DATA`, 26.8).
    /// Without validation the client sends plain `RowBinary`, and a `JSON` column travels as a
    /// `String` field. The price: the row struct must list **every column that has no default,
    /// in table order**; the client no longer checks it. Keep [`ClickHouse::client`] (validated)
    /// for reads and for tables without `JSON` columns.
    #[must_use]
    pub fn insert_client(&self) -> Client {
        self.base().with_validation(false)
    }

    /// `SELECT 1`.
    ///
    /// # Errors
    /// [`ClickHouseError`] when the server cannot be reached or rejects the call.
    pub async fn ping(&self) -> Result<(), ClickHouseError> {
        let one: u8 = self
            .call(self.inner.client.query_raw("SELECT 1").fetch_one::<u8>())
            .await?;
        if one == 1 {
            Ok(())
        } else {
            Err(ClickHouseError::Request(
                "unexpected ping answer".to_owned(),
            ))
        }
    }

    /// Runs one statement and discards the result.
    ///
    /// The text is sent verbatim: `?` is not a placeholder and `{name:Type}` is a server-side
    /// parameter (none is supplied).
    ///
    /// # Errors
    /// [`ClickHouseError`] when the server cannot be reached or rejects the statement.
    pub async fn execute(&self, sql: &str) -> Result<(), ClickHouseError> {
        self.call(self.base().query_raw(sql).execute()).await
    }

    /// Runs a future of this handle's client under the call timeout and maps its error.
    pub(crate) async fn call<T>(
        &self,
        fut: impl Future<Output = Result<T, clickhouse::error::Error>>,
    ) -> Result<T, ClickHouseError> {
        match tokio::time::timeout(self.inner.timeout, fut).await {
            Ok(result) => result.map_err(|e| self.map_error(&e)),
            Err(_) => Err(ClickHouseError::Timeout {
                url: self.inner.url.clone(),
                secs: self.inner.timeout.as_secs(),
            }),
        }
    }

    /// Turns a `clickhouse` error into a [`ClickHouseError`] with the password scrubbed.
    #[must_use]
    pub fn map_error(&self, error: &clickhouse::error::Error) -> ClickHouseError {
        let message = self.scrub(&error.to_string());
        match error {
            clickhouse::error::Error::Network(_) => ClickHouseError::Unreachable {
                url: self.inner.url.clone(),
                message,
            },
            clickhouse::error::Error::TimedOut => ClickHouseError::Timeout {
                url: self.inner.url.clone(),
                secs: self.inner.timeout.as_secs(),
            },
            _ => ClickHouseError::Request(message),
        }
    }

    fn scrub(&self, text: &str) -> String {
        if self.inner.password.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.inner.password, "[redacted]")
        }
    }
}
