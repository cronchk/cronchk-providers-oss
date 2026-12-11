//! The notification providers of cronchk.
//!
//! The engine sends alerts only through the [`Provider`] interface. Each
//! install configures its own providers in the `[providers.*]` tables of
//! `cronchk.toml`. [`Catalog::from_tables`] builds the configured providers
//! from these tables.
//!
//! Provider code contains no message text. The engine makes the title and
//! the text of each [`Message`] in the language of the organization.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use toml::Table;

pub mod email;
mod http;
pub mod settings;
// Slack and WhatsApp are optional: build.rs turns each one on when its file
// is in `src/`. The public copy of the catalog has only email and Telegram.
#[cfg(provider_slack)]
pub mod slack;
pub mod telegram;
#[cfg(provider_whatsapp)]
pub mod whatsapp;

pub use settings::ConfigErrors;

/// The HTTP client library of the catalog. The engine uses it for its own
/// HTTP requests (such as the watchdog), so that both use one version.
pub use reqwest;

/// The longest time of one HTTP request to a provider.
pub use http::REQUEST_TIMEOUT;

/// The version of the provider catalog (the crate version). The engine shows
/// it in its build info metric.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// An HTTP client with the TLS settings of the catalog: rustls with the
/// `ring` crypto provider and the certificate store of the system, no
/// redirects, and a time limit of `REQUEST_TIMEOUT` for each request.
pub fn http_client() -> Result<reqwest::Client, String> {
    http::client()
}

/// An HTTP client like `http_client`, which follows at most `redirects`
/// redirects. For a URL that an operator gives (such as a watchdog URL),
/// where a redirect to https is normal.
pub fn http_client_with_redirects(redirects: usize) -> Result<reqwest::Client, String> {
    http::client_with_redirects(redirects)
}

/// The names of the providers in this catalog, in the order of the docs.
pub const KINDS: &[&str] = &[
    telegram::KIND,
    #[cfg(provider_slack)]
    slack::KIND,
    email::KIND,
    #[cfg(provider_whatsapp)]
    whatsapp::KIND,
];

/// The kind of alert that a message tells about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// A run did not complete before its deadline.
    Late,
    /// A run completed with a failure.
    Failed,
    /// A job that was Late or Failed completed with success.
    Recovered,
    /// A test message from the webapp.
    Test,
}

impl AlertKind {
    /// The name of the kind, as the engine stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            AlertKind::Late => "late",
            AlertKind::Failed => "failed",
            AlertKind::Recovered => "recovered",
            AlertKind::Test => "test",
        }
    }
}

/// One alert message, ready to send. The engine makes the title and the text
/// in the language of the organization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub kind: AlertKind,
    /// The language tag of the text, `en-US` or `pt-BR`.
    pub language: String,
    pub organization: String,
    /// The job name. A test message has no job.
    pub job: Option<String>,
    /// The first line of the message.
    pub title: String,
    /// The body of the message. It can have line breaks.
    pub text: String,
    /// A link to the job page or to the dashboard.
    pub link: Option<String>,
}

impl Message {
    /// The message as plain text: the title, the text and the link, with a
    /// blank line between them.
    pub fn plain_text(&self) -> String {
        let mut out = self.title.clone();
        if !self.text.is_empty() {
            out.push_str("\n\n");
            out.push_str(&self.text);
        }
        if let Some(link) = &self.link {
            out.push_str("\n\n");
            out.push_str(link);
        }
        out
    }
}

/// A failed send or a failed settings check.
///
/// The text never contains a secret (a token, a password or a URL that has
/// a token).
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SendError {
    /// A temporary problem: a network error, a timeout, HTTP 429 or HTTP 5xx.
    /// Try again later: not before `after`, when the provider gave a time.
    ///
    /// The provider can have the message already (for example, when the
    /// connection broke after the provider accepted it). Then the next try
    /// sends it two times. A message two times is better than a lost alert.
    #[error("temporary error: {reason}")]
    Retry {
        reason: String,
        after: Option<Duration>,
    },
    /// A problem that does not go away: a bad receiver, bad credentials or
    /// another HTTP 4xx. Do not try again.
    #[error("permanent error: {0}")]
    Permanent(String),
}

impl SendError {
    /// A temporary problem with no wait time from the provider.
    pub fn retry(reason: impl Into<String>) -> SendError {
        SendError::Retry {
            reason: reason.into(),
            after: None,
        }
    }

    /// True for an error that can go away. Try again later.
    pub fn is_retry(&self) -> bool {
        matches!(self, SendError::Retry { .. })
    }

    /// The time to wait before the next try, when the provider gave one
    /// (HTTP 429).
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            SendError::Retry { after, .. } => *after,
            SendError::Permanent(_) => None,
        }
    }
}

/// A receiver with a bad format. The engine shows a hint for the provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReceiverError {
    #[error("the receiver is empty")]
    Empty,
    #[error("the receiver does not have the format of the provider")]
    Format,
}

/// A notification provider.
#[async_trait]
pub trait Provider: Send + Sync {
    /// The provider name, as in the `[providers.<name>]` table.
    fn kind(&self) -> &'static str;

    /// Test the credentials with the provider. This is an online check.
    async fn check_settings(&self) -> Result<(), SendError>;

    /// Test the format of one receiver. This is an offline check. Give the
    /// normal form of the receiver: store this form, so that the engine can
    /// find two receivers that are the same.
    fn check_receiver(&self, receiver: &str) -> Result<String, ReceiverError>;

    /// Send one message to one receiver.
    async fn send(&self, receiver: &str, message: &Message) -> Result<(), SendError>;
}

/// The checked settings of one provider.
enum ProviderConfig {
    Telegram(telegram::TelegramConfig),
    #[cfg(provider_slack)]
    Slack(slack::SlackConfig),
    Email(email::EmailConfig),
    #[cfg(provider_whatsapp)]
    WhatsApp(whatsapp::WhatsAppConfig),
}

/// The configured providers of an install.
#[derive(Clone, Default)]
pub struct Catalog {
    providers: BTreeMap<&'static str, Arc<dyn Provider>>,
}

impl Catalog {
    /// Build the providers from the `[providers.*]` tables. Report all the
    /// errors together.
    pub fn from_tables(tables: &BTreeMap<String, Table>) -> Result<Catalog, ConfigErrors> {
        let mut errors = ConfigErrors::default();
        let mut configs = Vec::new();
        for (name, table) in tables {
            let config = match name.as_str() {
                telegram::KIND => {
                    telegram::TelegramConfig::from_table(table).map(ProviderConfig::Telegram)
                }
                #[cfg(provider_slack)]
                slack::KIND => slack::SlackConfig::from_table(table).map(ProviderConfig::Slack),
                email::KIND => email::EmailConfig::from_table(table).map(ProviderConfig::Email),
                #[cfg(provider_whatsapp)]
                whatsapp::KIND => {
                    whatsapp::WhatsAppConfig::from_table(table).map(ProviderConfig::WhatsApp)
                }
                _ => Err(ConfigErrors::one(format!(
                    "providers.{name}: unknown provider (the providers are: {})",
                    KINDS.join(", ")
                ))),
            };
            match config {
                Ok(config) => configs.push(config),
                Err(more) => errors.extend(more),
            }
        }
        let mut catalog = Catalog::default();
        if configs.is_empty() && errors.is_empty() {
            return Ok(catalog);
        }
        // Start the HTTP client after the setting checks, so that a client
        // error comes with the setting errors.
        match http::client() {
            Ok(client) if errors.is_empty() => {
                for config in configs {
                    let provider: Arc<dyn Provider> = match config {
                        ProviderConfig::Telegram(config) => {
                            Arc::new(telegram::Telegram::new(config, client.clone()))
                        }
                        #[cfg(provider_slack)]
                        ProviderConfig::Slack(config) => {
                            Arc::new(slack::Slack::new(config, client.clone()))
                        }
                        ProviderConfig::Email(config) => match email::Email::new(config) {
                            Ok(provider) => Arc::new(provider),
                            Err(error) => {
                                errors.push(format!(
                                    "providers.email: the SMTP client cannot start: {error}"
                                ));
                                continue;
                            }
                        },
                        #[cfg(provider_whatsapp)]
                        ProviderConfig::WhatsApp(config) => {
                            Arc::new(whatsapp::WhatsApp::new(config, client.clone()))
                        }
                    };
                    catalog.insert(provider);
                }
                if errors.is_empty() {
                    Ok(catalog)
                } else {
                    Err(errors)
                }
            }
            Ok(_) => Err(errors),
            Err(error) => {
                errors.push(format!("providers: the HTTP client cannot start: {error}"));
                Err(errors)
            }
        }
    }

    /// Add a provider, or replace the provider of the same kind. Tests use
    /// this to add a fake provider.
    pub fn insert(&mut self, provider: Arc<dyn Provider>) {
        self.providers.insert(provider.kind(), provider);
    }

    /// The provider of a kind, if the install configured it.
    pub fn get(&self, kind: &str) -> Option<&Arc<dyn Provider>> {
        self.providers.get(kind)
    }

    /// The names of the configured providers, in name order.
    pub fn kinds(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.providers.keys().copied()
    }

    /// True when the install configured no provider.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }
}

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Catalog")
            .field("providers", &self.providers.keys().collect::<Vec<_>>())
            .finish()
    }
}

#[cfg(test)]
mod version_tests {
    #[test]
    fn version_is_the_crate_version() {
        assert_eq!(super::VERSION, env!("CARGO_PKG_VERSION"));
        assert!(!super::VERSION.is_empty());
    }
}
