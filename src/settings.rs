//! Read the settings of a provider from its raw TOML table.
//!
//! A value from an `_env` setting is always a string. A string setting also
//! accepts a whole number (for IDs written as numbers). Error texts never
//! contain a setting value, because a value can be a secret.

use std::collections::BTreeSet;
use std::fmt;

use toml::{Table, Value};
use url::Url;

/// The errors of the provider settings, one line for each error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConfigErrors(Vec<String>);

impl ConfigErrors {
    /// One error.
    pub fn one(error: String) -> ConfigErrors {
        ConfigErrors(vec![error])
    }

    /// The error lines.
    pub fn lines(&self) -> &[String] {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn push(&mut self, error: String) {
        self.0.push(error);
    }

    pub(crate) fn extend(&mut self, other: ConfigErrors) {
        self.0.extend(other.0);
    }
}

impl fmt::Display for ConfigErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("\n"))
    }
}

impl std::error::Error for ConfigErrors {}

/// True for `localhost` and the loopback addresses.
fn is_loopback(url: &Url) -> bool {
    url.host().is_some_and(|host| is_loopback_host(&host))
}

/// True for `localhost` and the loopback addresses.
pub(crate) fn is_loopback_host<S: AsRef<str>>(host: &url::Host<S>) -> bool {
    match host {
        url::Host::Domain(name) => name.as_ref().eq_ignore_ascii_case("localhost"),
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
    }
}

/// Reads the settings of one provider table and collects the errors.
pub(crate) struct Reader<'a> {
    provider: &'static str,
    table: &'a Table,
    used: BTreeSet<&'static str>,
    errors: ConfigErrors,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(provider: &'static str, table: &'a Table) -> Reader<'a> {
        Reader {
            provider,
            table,
            used: BTreeSet::new(),
            errors: ConfigErrors::default(),
        }
    }

    /// The full name of a setting, for error texts.
    pub(crate) fn name(&self, key: &str) -> String {
        format!("providers.{}.{key}", self.provider)
    }

    /// Add an error for a setting.
    pub(crate) fn error(&mut self, key: &str, problem: &str) {
        let name = self.name(key);
        self.errors.push(format!("{name}: {problem}"));
    }

    fn value(&mut self, key: &'static str) -> Option<&'a Value> {
        self.used.insert(key);
        self.table.get(key)
    }

    /// A string setting that must be set. Spaces at the ends are removed.
    pub(crate) fn required_string(&mut self, key: &'static str) -> Option<String> {
        let value = self.optional_string(key);
        if value.is_none() && !self.has_error_for(key) {
            self.error(key, "is not set");
        }
        value
    }

    /// A string setting that can be missing. An empty string counts as not
    /// set. A whole number is also accepted (for IDs written as numbers).
    pub(crate) fn optional_string(&mut self, key: &'static str) -> Option<String> {
        match self.value(key)? {
            Value::String(text) => {
                let text = text.trim();
                (!text.is_empty()).then(|| text.to_string())
            }
            Value::Integer(number) => Some(number.to_string()),
            _ => {
                self.error(key, "must be a string");
                None
            }
        }
    }

    /// A secret (such as a password) that can be missing, read as written:
    /// spaces at the ends are kept. An empty string counts as not set.
    pub(crate) fn optional_secret(&mut self, key: &'static str) -> Option<String> {
        match self.value(key)? {
            Value::String(text) => (!text.is_empty()).then(|| text.clone()),
            Value::Integer(number) => Some(number.to_string()),
            _ => {
                self.error(key, "must be a string");
                None
            }
        }
    }

    /// An HTTPS URL with a host and no user name, password, query or
    /// fragment. HTTP is accepted only for a loopback host (tests), because
    /// the requests carry tokens. Missing or empty gives `default`.
    pub(crate) fn url(&mut self, key: &'static str, default: &str) -> Option<Url> {
        let text = self
            .optional_string(key)
            .unwrap_or_else(|| default.to_string());
        match Url::parse(&text) {
            Ok(url)
                if (url.scheme() == "https" || (url.scheme() == "http" && is_loopback(&url)))
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none() =>
            {
                Some(url)
            }
            _ => {
                self.error(
                    key,
                    "must be an https URL with a host and no user name, password, query or \
                     fragment (http only for localhost)",
                );
                None
            }
        }
    }

    /// A port number (1 to 65535) that can be missing. A string with a
    /// number is accepted, because a value from an `_env` setting is a
    /// string.
    pub(crate) fn optional_port(&mut self, key: &'static str) -> Option<u16> {
        let port = match self.value(key)? {
            Value::Integer(number) => u16::try_from(*number).ok(),
            Value::String(text) if text.trim().is_empty() => return None,
            Value::String(text) => text.trim().parse::<u16>().ok(),
            _ => None,
        };
        match port {
            Some(port) if port > 0 => Some(port),
            _ => {
                self.error(key, "must be a port number from 1 to 65535");
                None
            }
        }
    }

    /// One of a list of words, in any case. Missing or empty gives
    /// `default`.
    pub(crate) fn choice(
        &mut self,
        key: &'static str,
        choices: &[&'static str],
        default: &'static str,
    ) -> Option<&'static str> {
        let Some(text) = self.optional_string(key) else {
            return (!self.has_error_for(key)).then_some(default);
        };
        let found = choices
            .iter()
            .copied()
            .find(|choice| choice.eq_ignore_ascii_case(&text));
        if found.is_none() {
            let list = choices
                .iter()
                .map(|choice| format!("\"{choice}\""))
                .collect::<Vec<_>>()
                .join(", ");
            self.error(key, &format!("must be one of {list}"));
        }
        found
    }

    fn has_error_for(&self, key: &str) -> bool {
        let prefix = format!("{}:", self.name(key));
        self.errors
            .lines()
            .iter()
            .any(|line| line.starts_with(&prefix))
    }

    /// Report the settings that the provider does not know, then give the
    /// errors.
    pub(crate) fn finish(mut self) -> Result<(), ConfigErrors> {
        let unknown: Vec<String> = self
            .table
            .keys()
            .filter(|key| !self.used.contains(key.as_str()))
            .cloned()
            .collect();
        for key in unknown {
            self.error(&key, "unknown setting");
        }
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(self.errors)
        }
    }
}
