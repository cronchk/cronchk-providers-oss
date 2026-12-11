//! Helpers for the provider tests.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use cronchk_providers::{AlertKind, Catalog, Message, Provider};
use toml::Table;

/// A job name with the characters that break Markdown and HTML.
pub const HARD_JOB_NAME: &str = "db_backup *nightly* <prod> & co";

/// Build one provider from its settings.
pub fn provider(kind: &str, settings: &[(&str, &str)]) -> Arc<dyn Provider> {
    let table: Table = settings
        .iter()
        .map(|(key, value)| (key.to_string(), toml::Value::from(*value)))
        .collect();
    let tables = BTreeMap::from([(kind.to_string(), table)]);
    let catalog = Catalog::from_tables(&tables).expect("valid settings");
    catalog.get(kind).expect("provider in catalog").clone()
}

/// A Late message for the job `HARD_JOB_NAME`.
pub fn late_message() -> Message {
    Message {
        kind: AlertKind::Late,
        language: "en-US".to_string(),
        organization: "Acme".to_string(),
        job: Some(HARD_JOB_NAME.to_string()),
        title: format!("Late: {HARD_JOB_NAME}"),
        text: "Run r1 did not complete in 15 minutes.".to_string(),
        link: Some("https://cronchk.example.com/o/acme/jobs/1".to_string()),
    }
}

/// Install the `ring` crypto provider for the test HTTP clients (the
/// providers do not need it: they bring their own TLS settings).
pub fn install_crypto_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// The URL of a local port with no server, for network errors.
pub fn closed_port_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = listener.local_addr().expect("address");
    drop(listener);
    format!("http://{address}")
}
