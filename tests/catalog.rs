//! Tests for the catalog and the provider settings.

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use cronchk_providers::{AlertKind, Catalog, KINDS, Message, Provider, ReceiverError, SendError};
use toml::Table;

fn tables(text: &str) -> BTreeMap<String, Table> {
    let mut root: Table = text.parse().expect("valid TOML");
    let providers = root.remove("providers").expect("providers table");
    providers
        .as_table()
        .expect("table")
        .iter()
        .map(|(name, value)| (name.clone(), value.as_table().expect("table").clone()))
        .collect()
}

fn errors(text: &str) -> Vec<String> {
    Catalog::from_tables(&tables(text))
        .expect_err("bad settings")
        .lines()
        .to_vec()
}

#[test]
fn no_tables_give_an_empty_catalog() {
    let catalog = Catalog::from_tables(&BTreeMap::new()).expect("catalog");
    assert!(catalog.is_empty());
}

#[test]
fn the_catalog_builds_the_configured_providers() {
    let catalog = Catalog::from_tables(&tables(
        r#"
        [providers.telegram]
        bot_token = "123:abc"
        [providers.email]
        smtp_host = "localhost"
        tls = "none"
        from = "cronchk <cronchk@example.com>"
        "#,
    ))
    .expect("catalog");
    assert_eq!(catalog.kinds().collect::<Vec<_>>(), ["email", "telegram"]);
    assert_eq!(
        catalog.get("telegram").expect("telegram").kind(),
        "telegram"
    );
    assert!(catalog.get("discord").is_none());
    assert_eq!(
        format!("{catalog:?}"),
        r#"Catalog { providers: ["email", "telegram"] }"#
    );
}

#[cfg(provider_slack)]
#[test]
fn the_catalog_builds_slack() {
    let catalog = Catalog::from_tables(&tables("[providers.slack]\nbot_token = \"xoxb-1\"\n"))
        .expect("catalog");
    assert_eq!(catalog.kinds().collect::<Vec<_>>(), ["slack"]);
}

/// The providers of this copy of the catalog: Slack and WhatsApp are
/// optional (build.rs).
fn expected_kinds() -> Vec<&'static str> {
    let mut kinds = vec!["telegram"];
    if cfg!(provider_slack) {
        kinds.push("slack");
    }
    kinds.push("email");
    if cfg!(provider_whatsapp) {
        kinds.push("whatsapp");
    }
    kinds
}

#[test]
fn the_kinds_list_has_each_provider() {
    assert_eq!(KINDS, expected_kinds());
}

#[test]
fn an_unknown_provider_is_an_error() {
    assert_eq!(
        errors("[providers.discord]\nwebhook = \"x\""),
        [format!(
            "providers.discord: unknown provider (the providers are: {})",
            expected_kinds().join(", ")
        )]
    );
}

#[test]
fn all_the_errors_come_together() {
    assert_eq!(
        errors(
            r#"
            [providers.telegram]
            chat = "x"
            api_url = "ftp://t.example.com"
            [providers.email]
            smtp_host = true
            "#
        ),
        [
            "providers.email.smtp_host: must be a string",
            "providers.email.from: is not set",
            "providers.telegram.bot_token: is not set",
            "providers.telegram.api_url: must be an https URL with a host and no user name, password, query or fragment (http only for localhost)",
            "providers.telegram.chat: unknown setting",
        ]
    );
}

#[test]
fn an_empty_token_is_not_set() {
    assert_eq!(
        errors("[providers.telegram]\nbot_token = \"  \""),
        ["providers.telegram.bot_token: is not set"]
    );
}

#[test]
fn a_bad_token_error_does_not_show_the_token() {
    let lines = errors("[providers.telegram]\nbot_token = \"123:secret value\"");
    assert_eq!(lines.len(), 1);
    assert!(lines[0].starts_with("providers.telegram.bot_token: is not a Telegram bot token"));
    assert!(!lines[0].contains("secret"));
    #[cfg(provider_slack)]
    {
        let lines = errors("[providers.slack]\nbot_token = \"xoxb secret\"");
        assert!(!lines[0].contains("secret"), "{}", lines[0]);
    }
}

#[test]
fn an_api_url_with_a_password_is_an_error() {
    let lines = errors(
        "[providers.telegram]\nbot_token = \"123:abc\"\napi_url = \"https://u:secret@proxy.example\"",
    );
    assert_eq!(
        lines,
        [
            "providers.telegram.api_url: must be an https URL with a host and no user name, password, query or fragment (http only for localhost)"
        ]
    );
}

#[test]
fn an_api_url_with_a_query_is_an_error() {
    assert_eq!(
        errors(
            "[providers.telegram]\nbot_token = \"123:abc\"\napi_url = \"https://t.example.com/?a=1\""
        ),
        [
            "providers.telegram.api_url: must be an https URL with a host and no user name, password, query or fragment (http only for localhost)"
        ]
    );
}

#[test]
fn a_whole_number_is_accepted_as_a_string() {
    // The Telegram token check then refuses the value, but the type is right.
    let lines = errors("[providers.telegram]\nbot_token = 123");
    assert!(
        lines[0].contains("is not a Telegram bot token"),
        "{}",
        lines[0]
    );
}

struct Fake;

#[async_trait]
impl Provider for Fake {
    fn kind(&self) -> &'static str {
        "telegram"
    }
    async fn check_settings(&self) -> Result<(), SendError> {
        Ok(())
    }
    fn check_receiver(&self, _receiver: &str) -> Result<String, ReceiverError> {
        Err(ReceiverError::Format)
    }
    async fn send(&self, _receiver: &str, _message: &Message) -> Result<(), SendError> {
        Err(SendError::retry("fake"))
    }
}

#[test]
fn insert_adds_or_replaces_a_provider() {
    let mut catalog = Catalog::default();
    catalog.insert(Arc::new(Fake));
    let provider = catalog.get("telegram").expect("fake");
    assert_eq!(provider.check_receiver("x"), Err(ReceiverError::Format));
}

#[test]
fn plain_text_joins_the_parts() {
    let mut message = Message {
        kind: AlertKind::Test,
        language: "pt-BR".into(),
        organization: "Acme".into(),
        job: None,
        title: "Teste".into(),
        text: String::new(),
        link: None,
    };
    assert_eq!(message.plain_text(), "Teste");
    message.text = "Linha 1\nLinha 2".into();
    message.link = Some("https://x.example".into());
    assert_eq!(
        message.plain_text(),
        "Teste\n\nLinha 1\nLinha 2\n\nhttps://x.example"
    );
    assert_eq!(AlertKind::Recovered.as_str(), "recovered");
}

#[test]
fn an_api_url_with_http_is_only_for_localhost() {
    let text =
        |url: &str| format!("[providers.telegram]\nbot_token = \"123:abc\"\napi_url = \"{url}\"");
    for url in [
        "http://127.0.0.1:9000",
        "http://localhost:9000/api",
        "http://[::1]:9000",
    ] {
        assert!(Catalog::from_tables(&tables(&text(url))).is_ok(), "{url}");
    }
    for url in [
        "http://api.telegram.org",
        "https://api.telegram.org#x",
        "http://10.0.0.1/api",
    ] {
        assert_eq!(errors(&text(url)).len(), 1, "{url}");
    }
}
